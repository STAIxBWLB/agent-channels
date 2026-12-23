//! Single-threaded fixture console. The listener and all cycles share one Session.
use super::*;
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    #[serde(rename = "test_send")]
    TestSend {
        id: String,
        revision: String,
    },
    Status {},
    Scan {},
    Register {
        slug: String,
        revision: String,
    },
    Settings {
        slug: String,
        priority: String,
        revision: String,
    },
    Pause {
        revision: String,
    },
    Resume {
        revision: String,
    },
    Once {
        revision: String,
    },
    Run {
        revision: String,
    },
}

fn scan(config: &Runtime, state: &Progress) -> Result<Vec<String>> {
    let tick = config
        .ticks
        .iter()
        .find(|t| t.at_ms > state.last_tick_ms)
        .ok_or(Error::Exhausted)?;
    let mut clock = tick.clock();
    let mut selection = Selection(Vec::new());
    for scan in &tick.scans {
        let room = config
            .rooms
            .iter()
            .find(|r| r.slug == scan.slug)
            .ok_or(Error::Registry)?;
        let target = Target {
            title: room.name.clone(),
            id: room.chat_id.clone(),
            window_id: scan.window_id,
            scan_id: scan.scan_id,
            now_ms: tick.at_ms,
        };
        let observed =
            FakeDriver::from_json(&encode(&scan.observation)?)?.observe_checked(&target)?;
        selection.0.push((target, observed));
    }
    selection.check(&mut clock)?;
    Ok(tick.scans.iter().map(|s| s.slug.clone()).collect())
}

struct Operator<'a> {
    root: &'a Path,
    session: &'a Session,
}

impl Operator<'_> {
    fn dispatch(&self, action: Action) -> Result<Value> {
        self.session.verify_binding()?;
        let mut config = Runtime::load(self.root)?;
        let mut state = Progress::load(self.root, &mut config)?;
        let mut reply = json!({});
        let mut command = None;
        use Action::*;
        match &action {
            Status {} => {}
            Scan {} => reply["scanned"] = json!(scan(&config, &state)?),
            Register { revision, .. }
            | Settings { revision, .. }
            | Pause { revision }
            | Resume { revision }
            | Once { revision }
            | TestSend { revision, .. }
            | Run { revision } => {
                if digest(&state)? != *revision {
                    return Err(Error::StaleRevision);
                }
                state.revision = Some(
                    state
                        .revision
                        .unwrap_or(0)
                        .checked_add(1)
                        .ok_or(Error::Checkpoint)?,
                );
                match &action {
                    Register { slug, .. } | Settings { slug, .. } => {
                        if state.pending.is_some() {
                            return Err(Error::PublicationPending);
                        }
                        if matches!(action, Register { .. })
                            && state.file_ledger
                            && files::pending(self.session)? > 0
                        {
                            return Err(Error::FileConfirmation);
                        }
                        let room = config
                            .rooms
                            .iter()
                            .find(|r| r.slug == *slug)
                            .ok_or(Error::Registry)?;
                        let priority = match &action {
                            Register { .. }
                                if !room.managed && scan(&config, &state)?.contains(slug) =>
                            {
                                reply["registered"] = json!(slug);
                                room.priority.clone()
                            }
                            Settings { priority, .. }
                                if room.managed
                                    && matches!(priority.as_str(), "low" | "medium" | "high") =>
                            {
                                priority.clone()
                            }
                            _ => return Err(Error::Registry),
                        };
                        state.overrides.insert(slug.clone(), priority);
                    }
                    TestSend { .. } => {}
                    Pause { .. } => command = Some(RelayAction::Pause),
                    Resume { .. } => command = Some(RelayAction::Resume),
                    Once { .. } => command = Some(RelayAction::Once),
                    Run { .. } => command = Some(RelayAction::Run),
                    _ => unreachable!(),
                }
                state.save(self.session, &mut || Ok(()))?;
                // Consume the revision before dispatch, even if the reply is lost.
                if let TestSend { id, .. } = &action {
                    reply["queue"] = json!(super::queue::dispatch(self.session, id)?);
                } else if let Some(command) = command {
                    apply(&config, state, Some(self.session), command)?;
                }
                config = Runtime::load(self.root)?;
                state = Progress::load(self.root, &mut config)?;
            }
        }
        reply["revision"] = json!(digest(&state)?);
        reply["rooms"] = json!(config.rooms);
        reply["health"] = json!(apply(&config, state, None, RelayAction::Status)?);
        Ok(reply)
    }
}

fn credential(session: &Session) -> Result<String> {
    let bytes = session
        .output(&session.local().join("operator.token"))?
        .ok_or(Error::OperatorToken)?;
    let token = std::str::from_utf8(&bytes)
        .map_err(|_| Error::OperatorToken)?
        .trim_end();
    if !token
        .strip_prefix("fixture-")
        .is_some_and(|key| key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(Error::OperatorToken);
    }
    Ok(format!("Bearer {token}"))
}

// One bounded HTTP/1.1 request per connection. No proxy, upgrade or streaming bodies.
fn request(stream: &mut TcpStream, op: &Operator<'_>) -> Result<Option<Value>> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut buf = [0; 8192];
    let mut used = 0;
    let receive = |stream: &mut TcpStream, dst: &mut [u8]| -> Result<usize> {
        stream.set_read_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
        let n = stream.read(dst)?;
        if n == 0 {
            return Err(Error::Invalid);
        }
        Ok(n)
    };
    let start = loop {
        used += receive(stream, &mut buf[used..])?;
        if let Some(i) = buf[..used].windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let mut lines = std::str::from_utf8(&buf[..start - 4])
        .map_err(|_| Error::Invalid)?
        .split("\r\n");
    let route = lines.next().ok_or(Error::Invalid)?;
    let mut headers = BTreeMap::new();
    for line in lines {
        let (key, value) = line.split_once(':').ok_or(Error::Invalid)?;
        if !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || headers
                .insert(key.to_ascii_lowercase(), value.trim())
                .is_some()
        {
            return Err(Error::Invalid);
        }
    }
    let host = stream.local_addr()?.to_string();
    if headers.get("host") != Some(&host.as_str())
        || headers.contains_key("transfer-encoding")
        || headers
            .get("origin")
            .is_some_and(|s| *s != format!("http://{host}"))
    {
        return Err(Error::Forbidden);
    }
    if route == "GET / HTTP/1.1" {
        return Ok(None);
    }
    if route != "POST /api HTTP/1.1" || headers.get("content-type") != Some(&"application/json") {
        return Err(Error::Forbidden);
    }
    if headers.get("authorization") != Some(&credential(op.session)?.as_str()) {
        return Err(Error::OperatorToken);
    }
    let len = headers
        .get("content-length")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| (1..=1024).contains(n) && start + n <= buf.len())
        .ok_or(Error::Invalid)?;
    while used < start + len {
        used += receive(stream, &mut buf[used..start + len])?;
    }
    if used != start + len {
        return Err(Error::Invalid);
    }
    op.dispatch(serde_json::from_slice(&buf[start..used]).map_err(|_| Error::Invalid)?)
        .map(Some)
}

fn respond(mut stream: TcpStream, op: &Operator<'_>) -> Result<()> {
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let (status, mime, body) = match request(&mut stream, op) {
        Ok(None) => ("200 OK", "text/html", include_bytes!("panel.html").to_vec()),
        Ok(Some(reply)) => ("200 OK", "application/json", encode(&reply)?),
        Err(e) => (
            "403 Forbidden",
            "application/json",
            encode(&json!({"error":e.code(),"advice":e.advice()}))?,
        ),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)?;
    // Deliver a complete refusal even when the client is still writing its body.
    stream.shutdown(std::net::Shutdown::Write)?;
    Ok(())
}

fn bind_error(error: std::io::Error) -> Error {
    if error.kind() == std::io::ErrorKind::AddrInUse {
        Error::PortBusy
    } else {
        Error::Listen
    }
}

pub(super) fn serve(root: &Path, port: u16) -> Result<Health> {
    if port < 1024 {
        return Err(Error::Invalid);
    }
    let (session, listener) = Session::acquire_after(root, |session| {
        credential(session)?;
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(bind_error)
    })?;
    let op = Operator {
        root,
        session: &session,
    };
    op.dispatch(Action::Status {})?;
    for incoming in listener.incoming().take(128) {
        let stream = incoming?;
        session.verify_binding()?;
        // A lost response cannot roll back a committed operation.
        let _ = respond(stream, &op);
    }
    execute(root, None, RelayAction::Status)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "fixture-0123456789abcdef0123456789abcdef";
    const RUNTIME: &[u8] = include_bytes!("../../../tests/fixtures/relay/runtime.json");

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir(root.join("bus")).unwrap();
        fs::create_dir(root.join("local")).unwrap();
        fs::write(root.join(".achan-relay"), b"achan-relay-fixture/v1\n").unwrap();
        fs::write(root.join("local/runtime.json"), RUNTIME).unwrap();
        (tmp, root)
    }

    #[test]
    fn relay_registration_preserves_permissions_unknown_fields_and_revision_order() {
        let (_tmp, root) = fixture();
        let mut config: Value = serde_json::from_slice(RUNTIME).unwrap();
        config["extension"] = json!({"future":true});
        let beta = json!({"slug":"beta","chat_id":"beta-id","name":"Beta","priority":"low","managed":false,"send_allowed":true,"opaque":42});
        config["rooms"].as_array_mut().unwrap().push(beta);
        let mut scan = config["ticks"][0]["scans"][0].clone();
        scan["slug"] = json!("beta");
        scan["observation"]["title"] = json!("Beta");
        scan["observation"]["id"] = json!("beta-id");
        scan["rows"] = json!([]);
        config["ticks"][0]["scans"]
            .as_array_mut()
            .unwrap()
            .push(scan);
        let path = root.join("local/runtime.json");
        fs::write(&path, config.to_string()).unwrap();
        let session = Session::acquire(&root).unwrap();
        let op = Operator {
            root: &root,
            session: &session,
        };
        assert!(matches!(run(&root, RelayAction::Run), Err(Error::Busy)));
        let call = |v| op.dispatch(serde_json::from_value(v).unwrap());
        let a = call(json!({"action":"scan"})).unwrap();
        assert_eq!(a["scanned"], json!(["alpha", "beta"]));
        let b = call(json!({"action":"register","slug":"beta","revision":a["revision"]})).unwrap();
        assert_eq!(b["registered"], "beta");
        assert_eq!(b["rooms"][1]["managed"], true);
        assert!(b["rooms"][1].get("opaque").is_none());
        assert_eq!(
            call(json!({"action":"pause","revision":a["revision"]})),
            Err(Error::StaleRevision)
        );
        let c = call(
            json!({"action":"settings","slug":"beta","priority":"high","revision":b["revision"]}),
        )
        .unwrap();
        assert_eq!(c["rooms"][1]["priority"], "high");
        assert_eq!(c["rooms"][1]["send_allowed"], true);
        assert_eq!(c["health"]["send_enabled"], false);
        drop(session);
        assert_eq!(run(&root, RelayAction::Once).unwrap().cycles, 1);
        assert_eq!(fs::read_to_string(path).unwrap(), config.to_string());
        let rooms: Value =
            serde_json::from_slice(&fs::read(root.join("bus/rooms/rooms.json")).unwrap()).unwrap();
        assert_eq!(rooms["rooms"], c["rooms"]);
    }

    #[test]
    fn relay_room_changes_report_unfinished_publication() {
        let (_tmp, root) = fixture();
        let config = crate::cycles::interrupt_publication(&root, RelayAction::Once);
        fs::write(root.join("local/runtime.json"), config.to_string()).unwrap();
        let session = Session::acquire(&root).unwrap();
        let op = Operator {
            root: &root,
            session: &session,
        };
        let info = op.dispatch(Action::Status {}).unwrap();
        let revision = info["revision"].as_str().unwrap().to_owned();
        for action in [
            Action::Register {
                slug: "beta".into(),
                revision: revision.clone(),
            },
            Action::Settings {
                slug: "alpha".into(),
                priority: "low".into(),
                revision,
            },
        ] {
            assert_eq!(op.dispatch(action), Err(Error::PublicationPending));
        }
    }

    #[test]
    fn relay_registration_waits_for_file_only_hold() {
        let (_tmp, root) = fixture();
        let mut config: Value = serde_json::from_slice(RUNTIME).unwrap();
        let files: Value =
            serde_json::from_slice(include_bytes!("../../../tests/fixtures/relay/file.json"))
                .unwrap();
        let scan = &mut config["ticks"][0]["scans"][0];
        scan["rows"][0]["file_name"] = json!("sample.txt");
        scan["files"] = json!([files[0]]);
        config["rooms"].as_array_mut().unwrap().push(json!({"slug":"beta","chat_id":"beta-id","name":"Beta","priority":"low","managed":false,"send_allowed":false}));
        let mut candidate = config["ticks"][1]["scans"][0].clone();
        candidate["slug"] = json!("beta");
        candidate["observation"]["title"] = json!("Beta");
        candidate["observation"]["id"] = json!("beta-id");
        config["ticks"][1]["scans"]
            .as_array_mut()
            .unwrap()
            .push(candidate);
        fs::write(root.join("local/runtime.json"), config.to_string()).unwrap();
        let h = run(&root, RelayAction::Once).unwrap();
        assert!(!h.pending);
        assert_eq!(h.pending_files, 1);
        let session = Session::acquire(&root).unwrap();
        let op = Operator {
            root: &root,
            session: &session,
        };
        let info = op.dispatch(Action::Scan {}).unwrap();
        assert_eq!(
            op.dispatch(Action::Register {
                slug: "beta".into(),
                revision: info["revision"].as_str().unwrap().into()
            }),
            Err(Error::FileConfirmation)
        );
        assert_eq!(
            op.dispatch(Action::Status {}).unwrap()["revision"],
            info["revision"]
        );
    }

    #[test]
    fn relay_panel_names_an_occupied_port_without_changing_state() {
        let (_tmp, root) = fixture();
        fs::write(root.join("local/operator.token"), TOKEN).unwrap();
        let files = || {
            ["", "local", "bus"].map(|dir| {
                let mut all: Vec<_> = fs::read_dir(root.join(dir))
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .map(|p| (p.is_file().then(|| fs::read(&p).unwrap()), p))
                    .collect();
                all.sort();
                all
            })
        };
        let before = files();
        let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        let error = run(&root, RelayAction::Panel(port)).err().unwrap();
        assert_eq!(error.code(), "port_busy");
        assert!(error.advice().contains("another port"));
        // A first start must not even leave a new session binding.
        assert_eq!(files(), before);
        let other = bind_error(std::io::ErrorKind::PermissionDenied.into());
        assert_eq!(other.code(), "listen");
        assert!(other.advice().contains("127.0.0.1"));
    }

    #[test]
    fn relay_panel_queue_checks_the_same_switch_and_claim_as_dispatch() {
        let (_sender, relay, _keys, id) = crate::queue_tests::setup();
        let session = Session::acquire(relay.path()).unwrap();
        let op = Operator {
            root: relay.path(),
            session: &session,
        };
        let attempt = || {
            let status = op.dispatch(Action::Status {}).unwrap();
            op.dispatch(Action::TestSend {
                id: id.clone(),
                revision: status["revision"].as_str().unwrap().into(),
            })
            .unwrap()
        };
        let file = session.local().join("queue.json");
        let original = fs::read(&file).unwrap();
        let mut disabled: Value = serde_json::from_slice(&original).unwrap();
        disabled["enabled"] = json!(false);
        fs::write(&file, disabled.to_string()).unwrap();
        assert_eq!(attempt()["queue"], "not_authorized");
        fs::write(&file, original).unwrap();
        assert_eq!(attempt()["queue"], "recorded");
        assert_eq!(
            crate::dispatch(&session, &id),
            Ok(crate::QueueStatus::Recorded)
        );
    }

    #[test]
    fn relay_http_auth_origin_and_command_allowlist() {
        let (_tmp, root) = fixture();
        assert!(matches!(
            run(&root, RelayAction::Panel(8123)),
            Err(Error::OperatorToken)
        ));
        assert!(!root.join("local/binding.json").exists());
        fs::write(root.join("local/operator.token"), TOKEN).unwrap();
        let session = Session::acquire(&root).unwrap();
        let op = Operator {
            root: &root,
            session: &session,
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let send = |token: &str, extra: &str, body: Value| {
            let mut client = TcpStream::connect(addr).unwrap();
            let (server, _) = listener.accept().unwrap();
            let data = body.to_string();
            let payload = format!(
                "POST /api HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
                data.len()
            );
            client.write_all(payload.as_bytes()).unwrap();
            respond(server, &op).unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            assert!(!response.contains(TOKEN));
            let (head, data) = response.split_once("\r\n\r\n").unwrap();
            let value: Value = serde_json::from_str(data).unwrap();
            if head.starts_with("HTTP/1.1 200") {
                Ok(value)
            } else {
                Err(value)
            }
        };
        let info = send(TOKEN, "", json!({"action":"status"})).unwrap();
        let pause = json!({"action":"pause","revision":info["revision"]});
        assert!(send("bad", "", pause.clone()).is_err());
        assert!(send(TOKEN, "Origin: https://example.invalid\r\n", pause.clone()).is_err());
        assert!(send(TOKEN, "Host: example.invalid\r\n", pause.clone()).is_err());
        for action in ["send", "test_send", "close", "accept"] {
            assert!(send(TOKEN, "", json!({"action":action})).is_err());
        }
        assert!(!root.join("local/progress.json").exists());
        let test = json!({
            "action":"test_send", "id":"11223344-5566-4788-99aa-bbccddeeff00",
            "revision":info["revision"]
        });
        assert!(send("bad", "", test.clone()).is_err());
        for field in ["text", "approval", "target"] {
            let mut extra = test.clone();
            extra[field] = json!("forbidden");
            assert!(send(TOKEN, "", extra).is_err());
        }
        assert!(!root.join("local/progress.json").exists());
        let queued = send(TOKEN, "", test.clone()).unwrap();
        assert_eq!(queued["queue"], "pending");
        assert_ne!(queued["revision"], info["revision"]);
        assert_eq!(
            send(TOKEN, "", test).unwrap_err()["error"],
            "stale_revision"
        );
        let pause = json!({"action":"pause","revision":queued["revision"]});
        let paused = send(TOKEN, "", pause.clone()).unwrap();
        assert_eq!(paused["health"]["paused"], true);
        let stale = send(TOKEN, "", pause).unwrap_err();
        assert_eq!(stale["error"], "stale_revision");
        assert_eq!(stale["advice"], Error::StaleRevision.advice());
        let once = send(
            TOKEN,
            "",
            json!({"action":"once","revision":paused["revision"]}),
        )
        .unwrap();
        assert_eq!(once["health"]["cycles"], 1);
        assert_eq!(once["health"]["paused"], true);
    }
}
