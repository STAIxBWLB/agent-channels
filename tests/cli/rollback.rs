//! The packaged program stays inert, and the takeover preview is read-only.
use super::*;

#[cfg(unix)]
mod package {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn inert(binary: &Path) -> Output {
        Command::new("sh")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/check-inert.sh"))
            .arg(binary)
            .output()
            .unwrap()
    }

    #[cfg(not(all(feature = "relay", target_os = "macos")))]
    #[test]
    fn rollback_package_check_passes_for_the_default_build() {
        let out = inert(Path::new(env!("CARGO_BIN_EXE_achan")));
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn rollback_package_check_catches_a_start_a_write_and_a_relay_role() {
        let tmp = tempfile::tempdir().unwrap();
        let normal = "case \"$1\" in relay) exit 2;; doctor|collect) exit 1;; esac\n";
        let with_relay = "case \"$1\" in doctor|collect) exit 1;; esac\n";
        for (body, reason) in [
            (format!("launchctl load x\n{normal}"), "started: launchctl"),
            (format!("gws read\n{normal}"), "started: gws"),
            (
                format!("echo x > \"$HOME/Library/LaunchAgents/x\"\n{normal}"),
                "changed the synthetic root",
            ),
            (
                format!("echo '\"runnable\":true'\n{normal}"),
                "runnable provider",
            ),
            (with_relay.to_owned(), "achan relay kakao"),
        ] {
            let fake = tmp.path().join("achan");
            fs::write(&fake, format!("#!/bin/sh\n{body}exit 0\n")).unwrap();
            fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
            let out = inert(&fake);
            let text = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{reason}");
            assert!(text.contains(reason), "{reason}: {text}");
        }
    }
}

#[cfg(all(feature = "relay", target_os = "macos"))]
mod preview {
    use super::*;
    use serde_json::json;
    use sha2::{Digest, Sha256};

    fn rehearsal() -> (TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for dir in ["legacy/held", "programs", "relay/local", "relay/bus"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join(".achan-rehearsal"), b"achan-rehearsal/v1\n").unwrap();
        fs::write(root.join("relay/.achan-relay"), b"achan-relay-fixture/v1\n").unwrap();
        let runtime = include_bytes!("../fixtures/relay/runtime.json");
        fs::write(root.join("relay/local/runtime.json"), runtime).unwrap();
        let runtime: Value = serde_json::from_slice(runtime).unwrap();
        let service = |name: &str, on: bool| {
            fs::write(root.join("programs").join(name), name).unwrap();
            json!({"program":name,"sha256":format!("{:x}", Sha256::digest(name)),
                "respawn":"while_loaded","loaded":on,"running":on,"driver_active":on,"sending":on})
        };
        let services = json!({"schema":"achan-fake-services/v1",
            "legacy":service("legacy", true),"achan":service("achan", false)});
        fs::write(root.join("services.json"), services.to_string()).unwrap();
        fs::write(root.join("legacy/config.json"), r#"{"send_enabled":true}"#).unwrap();
        let checkpoint = json!({
            "schema":"achan-relay-checkpoint/v1","protocol":"kakao-relay/v1",
            "rooms":runtime["rooms"],
            "claims":{"paused":false,"last_ms":0,"daily_ms":null,"interval_ms":null,"blocks":0},
            "last_tick_ms":0,"last_cycle_finished":null,
            "counts":{"cycles":0,"messages":0,"content_differences":0},
            "dedupe":{"rings":{},"high_water":{},"retry":{}},"dates":{},"failures":{},
            "failure_cycles":{},"file_claims":null,"sends":{},"future":"PRIVATE_FUTURE"
        });
        fs::write(root.join("legacy/checkpoint.json"), checkpoint.to_string()).unwrap();
        (tmp, root)
    }

    fn ask(root: &Path, args: &[&str], code: i32) -> String {
        let before = snapshot(root);
        let out = achan(root)
            .env_clear()
            .env("HOME", root)
            .env("PATH", root)
            .arg("--workspace")
            .arg(root)
            .args(["relay", "kakao"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(snapshot(root), before, "preview changed the rehearsal");
        for bytes in [&out.stdout, &out.stderr] {
            let text = String::from_utf8_lossy(bytes);
            for private in ["PRIVATE_", "Fixture A", "fixture-alpha", "alpha"] {
                assert!(!text.contains(private), "private preview output");
            }
            assert!(!text.contains(root.to_string_lossy().as_ref()));
        }
        check(out, code)
    }

    fn reply(root: &Path, code: i32) -> Value {
        serde_json::from_str(&ask(root, &["preview", "--json"], code)).unwrap()
    }

    #[test]
    fn rollback_preview_command_reports_counts_and_blockers_without_writing() {
        let (_tmp, root) = rehearsal();
        let found = reply(&root, 0);
        assert_eq!(found["ok"], true);
        assert_eq!(found["phase"], "legacy");
        assert_eq!(found["rooms"], 1);
        assert_eq!(found["unknown_fields"], 1);
        assert_eq!(found["blockers"], json!([]));
        assert!(ask(&root, &["preview"], 0).contains("Uncertain sends"));

        let path = root.join("services.json");
        let mut services: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        services["achan"]["loaded"] = json!(true);
        fs::write(&path, services.to_string()).unwrap();
        let found = reply(&root, 1);
        assert_eq!(found["ok"], false);
        assert_eq!(found["blockers"], json!(["dual_ownership"]));
        assert!(ask(&root, &["preview"], 1).contains("dual_ownership"));

        fs::remove_file(root.join(".achan-rehearsal")).unwrap();
        assert_eq!(reply(&root, 1)["error"], "marker");
        // Neither the services nor their tool has a default.
        for action in ["takeover", "rollback", "collect"] {
            ask(&root, &[action], 2);
            ask(&root, &[action, "--apply", "--binding=/binding.json"], 2);
            // Refused before there is a plan, so nothing was touched.
            for more in [&[][..], &["--apply"]] {
                let mut args = vec![action, "--binding=/binding.json", "--tool=tool", "--json"];
                args.extend(more);
                let found: Value = serde_json::from_str(&ask(&root, &args, 1)).unwrap();
                assert_eq!(found["error"], "service_tool");
                assert_eq!(found["applied"], false);
                args.extend(["--workspace", "missing"]);
                let out = achan(&root).args(["relay", "kakao"]).args(&args).output();
                let found: Value = serde_json::from_str(&check(out.unwrap(), 1)).unwrap();
                assert_eq!(
                    (&found["error"], &found["applied"]),
                    (&json!("non_canonical"), &json!(false))
                );
            }
        }
    }

    #[test]
    #[ignore = "the program that the next test starts as a relay"]
    fn synthetic_relay() {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }

    /// A service tool of a few lines. It starts and ends a copy of this test
    /// program under its own directory, and nothing else.
    struct Tool {
        dir: PathBuf,
        _tmp: TempDir,
    }

    const TOOL: &str = r#"#!/bin/sh
cd "${0%/*}" || exit 1
echo "$*" >> log
case $1 in
  bootstrap) name=$(/usr/bin/sed -n 's:.*<key>Label</key><string>\(.*\)</string>.*:\1:p' "$3");;
  enable) test ! -e fail || exit 5;;
  *) name=${2##*/};;
esac
case $1 in
  print) test ! -e blind || exit 5; test -e "$name.pid" || exit 113;;
  bootstrap) "./$name" --ignored synthetic_relay >/dev/null 2>&1 & echo $! > "$name.pid";;
  bootout) kill "$(/bin/cat "$name.pid")" && /bin/rm "$name.pid";;
esac
"#;

    impl Tool {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().canonicalize().unwrap();
            let program = std::env::current_exe().unwrap();
            let digest = |path: &Path| {
                let bytes = fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                format!("{:x}", Sha256::digest(bytes))
            };
            let mut binding = json!({"schema":"achan-service-binding/v1"});
            for role in ["legacy", "achan"] {
                let name = format!("synthetic.{role}");
                let file = |suffix: &str| dir.join(format!("{name}{suffix}"));
                fs::copy(&program, file("")).unwrap();
                let definition = format!(
                    "<plist><dict>\n<key>Label</key><string>{name}</string>\n\
                     <key>Program</key><string>{}</string>\n</dict></plist>\n",
                    file("").display()
                );
                fs::write(file(".definition"), definition).unwrap();
                fs::write(file(".driver"), format!("driver {role}")).unwrap();
                binding[role] = json!({"service":name});
                for (key, suffix) in [
                    ("program", ""),
                    ("definition", ".definition"),
                    ("driver", ".driver"),
                ] {
                    binding[role][key] = json!(file(suffix));
                    binding[role][format!("{key}_sha256")] = json!(digest(&file(suffix)));
                }
            }
            fs::write(dir.join("binding.json"), binding.to_string()).unwrap();
            fs::write(dir.join("tool"), TOOL).unwrap();
            fs::set_permissions(dir.join("tool"), fs::Permissions::from_mode(0o700)).unwrap();
            let tool = Self { dir, _tmp: tmp };
            let old = tool.dir.join("synthetic.legacy.definition");
            tool.call(&["bootstrap", "gui/0", old.to_str().unwrap()]);
            tool.changes();
            tool
        }

        fn call(&self, args: &[&str]) {
            let done = Command::new(self.dir.join("tool")).args(args).status();
            assert!(done.unwrap().success());
        }

        fn args(&self, action: &str, more: &[&str]) -> Vec<String> {
            let file = |name: &str| self.dir.join(name).display().to_string();
            let own = [
                action.to_owned(),
                format!("--binding={}", file("binding.json")),
                format!("--tool={}", file("tool")),
            ];
            own.into_iter()
                .chain(more.iter().map(|arg| (*arg).to_owned()))
                .collect()
        }

        /// Every call since the last time that was not a look.
        fn changes(&self) -> Vec<String> {
            let log = fs::read_to_string(self.dir.join("log")).unwrap_or_default();
            fs::write(self.dir.join("log"), "").unwrap();
            let changes = log.lines().filter(|line| !line.starts_with("print "));
            changes.map(str::to_owned).collect()
        }

        fn running(&self) -> [bool; 2] {
            ["legacy", "achan"].map(|role| self.dir.join(format!("synthetic.{role}.pid")).exists())
        }
    }

    impl Drop for Tool {
        fn drop(&mut self) {
            for (role, running) in ["legacy", "achan"].into_iter().zip(self.running()) {
                if running {
                    let target = format!("gui/0/synthetic.{role}");
                    let _ = Command::new(self.dir.join("tool"))
                        .args(["bootout", &target])
                        .status();
                }
            }
        }
    }

    /// The printed calls without the tool's own path.
    fn planned(plan: &Value, tool: &Tool) -> Vec<String> {
        let calls = plan.as_array().unwrap().iter().map(|call| {
            let mut call = call
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap());
            assert_eq!(call.next().map(Path::new), Some(&*tool.dir.join("tool")));
            call.collect::<Vec<_>>().join(" ")
        });
        calls.collect()
    }

    #[test]
    fn rollback_commands_show_every_change_and_make_none_without_apply() {
        let (_tmp, root) = rehearsal();
        let tool = Tool::new();
        let command = |action: &str, more: &[&str]| {
            let mut command = achan(&root);
            command
                .env_clear()
                .arg("--workspace")
                .arg(&root)
                .args(["relay", "kakao"])
                .args(tool.args(action, more));
            command
        };
        // The whole output is one document, with or without a change.
        let run = |action: &str, more: &[&str], code: i32| -> Value {
            let text = check(command(action, more).output().unwrap(), code);
            assert!(text.starts_with(r#"{"plan":{"#), "{text}");
            serde_json::from_str(&text).unwrap()
        };

        let before = snapshot(&root);
        let found = run("takeover", &["--json"], 0);
        assert_eq!(
            (&found["ok"], &found["applied"]),
            (&json!(true), &json!(false))
        );
        assert_eq!(found["phase"], "legacy");
        let mut plan = planned(&found["plan"]["calls"], &tool);
        assert_eq!(plan.len(), 6);
        assert_eq!(planned(&found["plan"]["calls_on_hold"], &tool), plan[..4]);
        assert!(check(command("takeover", &[]).output().unwrap(), 0).contains("bootstrap"));

        // A plan that the command would refuse is not reported as good.
        for action in ["collect", "rollback"] {
            let found = run(action, &["--json"], 1);
            assert_eq!(
                (&found["ok"], &found["compatible"]),
                (&json!(false), &json!(false))
            );
            assert_eq!(found["blockers"], json!(["wrong_phase"]), "{action}");
            let found = run(action, &["--apply", "--json"], 1);
            assert_eq!(found["applied"], false, "{action}");
            assert!(found.get("next").is_none(), "{action}");
        }

        // The plan cannot be shown, so nothing follows it.
        for more in [&["--apply"][..], &["--json"], &["--apply", "--json"]] {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let out = command("takeover", more).stdout(writer).output().unwrap();
            assert_eq!(out.status.code(), Some(1));
            let error = String::from_utf8(out.stderr).unwrap();
            assert!(error.contains("nothing was changed"), "{error}");
            assert!(!error.contains("panicked"), "{error}");
        }
        assert_eq!(tool.changes(), [""; 0]);
        assert_eq!(tool.running(), [true, false]);
        assert_eq!(snapshot(&root), before);

        let found = run("takeover", &["--apply", "--json"], 0);
        assert_eq!(planned(&found["plan"]["calls"], &tool), plan);
        assert_eq!(
            (&found["ok"], &found["applied"]),
            (&json!(true), &json!(true))
        );
        assert_eq!(found["phase"], "active");
        // The new relay was not loaded, so it was not removed.
        plan.remove(1);
        assert_eq!(tool.changes(), plan);
        assert_eq!(tool.running(), [false, true]);

        assert_eq!(
            run("takeover", &["--json"], 1)["blockers"],
            json!(["wrong_phase"])
        );
        assert_eq!(run("rollback", &["--json"], 0)["ok"], true);
        assert_eq!(run("collect", &["--json"], 0)["ok"], true);
        let found = run("collect", &["--apply", "--json"], 0);
        assert_eq!(found["plan"]["calls"], json!([]));
        assert_eq!(found["ok"], true);
        assert_eq!(tool.changes(), [""; 0]);

        // A lock is met before the first change.
        let held = fs::File::open(root.join("relay/bus")).unwrap();
        held.try_lock().unwrap();
        let before = snapshot(&root);
        let found = run("collect", &["--apply", "--json"], 1);
        assert_eq!(
            (&found["error"], &found["applied"]),
            (&json!("busy"), &json!(false)),
            "{found}"
        );
        assert!(found.get("next").is_none());
        assert_eq!(snapshot(&root), before);
        drop(held);

        // So is a tool that does not answer. The first reading comes after it.
        let blind = tool.dir.join("blind");
        fs::write(&blind, "").unwrap();
        let found = run("collect", &["--apply", "--json"], 1);
        assert_eq!(
            (&found["error"], &found["applied"]),
            (&json!("service_tool"), &json!(false)),
            "{found}"
        );
        assert!(found.get("next").is_none());
        assert_eq!(snapshot(&root), before);
        fs::remove_file(blind).unwrap();

        // After that reading it is unknown, although no service was called.
        let progress = root.join("relay/local/progress.json");
        let mode = |bits| {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&progress, fs::Permissions::from_mode(bits)).unwrap();
        };
        mode(0o000);
        let found = run("collect", &["--apply", "--json"], 1);
        mode(0o600);
        assert_eq!(found["error"], "storage", "{found}");
        assert_eq!(found.get("applied"), Some(&Value::Null));
        assert!(found["next"].is_string());
        assert_eq!(tool.changes(), [""; 0]);

        let text = check(command("rollback", &["--apply"]).output().unwrap(), 0);
        let (plan, result) = text.split_once("rolled_back").unwrap();
        assert!(plan.contains("bootstrap") && !result.contains("bootstrap"));
        assert_eq!(tool.running(), [true, false]);
        assert_eq!(tool.changes().len(), 5);

        // A call that fails half way leaves an unknown state behind.
        fs::write(tool.dir.join("fail"), "").unwrap();
        let found = run("takeover", &["--apply", "--json"], 1);
        assert_eq!(found.get("applied"), Some(&Value::Null));
        let next = found["next"].as_str().unwrap();
        assert!(next.contains("without --apply"));
        assert!(!tool.changes().is_empty());
        fs::remove_file(tool.dir.join("fail")).unwrap();
        check(command("rollback", &["--apply"]).output().unwrap(), 0);
        tool.changes();

        // Neither does a hold count as a completed change.
        check(command("takeover", &["--apply"]).output().unwrap(), 0);
        let saved = fs::read(&progress).unwrap();
        fs::write(&progress, "damaged").unwrap();
        let found = run("collect", &["--apply", "--json"], 1);
        assert_eq!(found.get("applied"), Some(&Value::Null));
        assert!(found["next"].is_string());
        let found = run("rollback", &["--apply", "--json"], 1);
        assert_eq!(found["phase"], "held");
        assert_eq!(
            (found.get("applied"), tool.running()),
            (Some(&Value::Null), [false; 2])
        );
        assert!(found["next"].is_string());
        fs::write(&progress, saved).unwrap();
        check(command("rollback", &["--apply"]).output().unwrap(), 0);
        tool.changes();

        // The preview of a rehearsal has no binding, and says what to run here.
        // An older version did not record the services of a rehearsal, and that
        // one cannot go on.
        let journal = root.join("takeover.json");
        let bound = fs::read(&journal).unwrap();
        let mut older: Value = serde_json::from_slice(&bound).unwrap();
        assert!(older.as_object_mut().unwrap().remove("services").is_some());
        for saved in [older.to_string().into_bytes(), bound] {
            fs::write(&journal, saved).unwrap();
            let found = reply(&root, 1);
            assert_eq!(found["error"], "service_binding");
            let advice = found["advice"].as_str().unwrap();
            assert!(advice.contains("--binding") && advice.contains("without --apply"));
            assert!(advice.contains("start a new synthetic rehearsal"));
        }

        // A changed program is refused before anything stops.
        fs::write(tool.dir.join("synthetic.achan"), "changed").unwrap();
        let found = run("takeover", &["--apply", "--json"], 1);
        assert_eq!(
            (&found["ok"], &found["applied"]),
            (&json!(false), &json!(false))
        );
        assert!(found.get("next").is_none());
        assert_eq!(tool.changes(), [""; 0]);
        assert_eq!(tool.running(), [true, false]);
    }

    #[test]
    fn rollback_export_command_writes_one_new_checkpoint_or_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, root) = rehearsal();
        let rooms = root.join("relay/local/runtime.json");
        let mut runtime: Value =
            serde_json::from_slice(include_bytes!("../fixtures/relay/runtime.json")).unwrap();
        runtime["schedule"] = json!({"mode":"daily","at":"11:45"});
        fs::write(&rooms, runtime.to_string()).unwrap();
        let copy = root.join("copy");
        for dir in ["state", "bus/status", "bus/rooms"] {
            fs::create_dir_all(copy.join(dir)).unwrap();
        }
        let ended = json!({"cycle_id":"c","kind":"manual","outcome":"completed",
            "started_at":"2026-01-10T11:45:01+09:00","finished_at":"2026-01-10T11:45:02+09:00",
            "rooms_read":1,"rooms_failed":0,"new_messages":0,"files_captured":0});
        for (name, value) in [
            ("state/dedupe.json", json!({"rings":{},"origins":{}})),
            (
                "bus/status/last-cycle.json",
                json!({"schema":"kakao-cycle/v1","last_ended":ended,"last_with_news":null}),
            ),
            (
                "bus/rooms/rooms.json",
                json!({"rooms":[{"name":"Fixture A","slug":"alpha","last_message":"PRIVATE_LAST"}]}),
            ),
        ] {
            fs::write(copy.join(name), value.to_string()).unwrap();
        }
        let settings = "schedule:\n  time: \"11:45\"\nchats:\n  - name: Fixture A\n    \
                        enabled: true\n    priority: high\n";
        fs::write(copy.join("config.yaml"), settings).unwrap();
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o700)).unwrap();

        let args = |out: &str| {
            [
                "export".to_owned(),
                format!("--copy={}", copy.display()),
                format!("--rooms={}", rooms.display()),
                format!("--out={out}"),
            ]
        };
        // `ask` proves that a refusal changes nothing and names nothing private.
        let refused = |out: &str, more: &[&str]| {
            let args = args(out);
            let args = args.iter().map(String::as_str).chain(more.iter().copied());
            ask(&root, &args.collect::<Vec<_>>(), 1)
        };
        let error = |out: &str| -> Value {
            let found: Value = serde_json::from_str(&refused(out, &["--json"])).unwrap();
            assert_eq!(found["ok"], false);
            found["error"].clone()
        };
        assert_eq!(error("out.json"), "non_canonical");
        assert_eq!(error(copy.join("out.json").to_str().unwrap()), "isolation");
        let existing = root.join("legacy/checkpoint.json");
        let out = existing.to_str().unwrap();
        // An older checkpoint in the takeover directory stops the runbook.
        assert_eq!(error(out), "conflict");
        fs::remove_file(&existing).unwrap();

        let marker = copy.join("state/files.json");
        fs::write(&marker, r#"{"dropped":["PRIVATE_ROOM"]}"#).unwrap();
        assert!(refused(out, &[]).contains("file_pending"));
        fs::remove_file(marker).unwrap();

        let done = achan(&root)
            .args(["relay", "kakao"])
            .args(args(out))
            .arg("--json")
            .output()
            .unwrap();
        let found: Value = serde_json::from_str(&check(done, 0)).unwrap();
        assert_eq!(
            (&found["ok"], &found["written"]),
            (&json!(true), &json!(true))
        );
        // The next command of the runbook reads that very file.
        let tool = Tool::new();
        let done = achan(&root)
            .arg("--workspace")
            .arg(&root)
            .args(["relay", "kakao"])
            .args(tool.args("takeover", &["--json"]))
            .output()
            .unwrap();
        let found: Value = serde_json::from_str(&check(done, 0)).unwrap();
        assert_eq!(
            (&found["phase"], &found["blockers"]),
            (&json!("legacy"), &json!([]))
        );
        // The older checkpoint had one unknown field.
        assert_eq!(reply(&root, 0)["unknown_fields"], 0);
        assert_eq!(error(out), "conflict");
    }

    #[test]
    fn rollback_preview_defaults_to_the_physical_current_directory() {
        let (_tmp, root) = rehearsal();
        let links = tempfile::tempdir().unwrap();
        let alias = links.path().canonicalize().unwrap().join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        let ask = |dir: &Path, workspace: &[&str], code: i32| -> Value {
            let before = snapshot(&root);
            let out = achan(dir)
                .env("PWD", dir)
                .args(workspace)
                .args(["relay", "kakao", "preview", "--json"])
                .output()
                .unwrap();
            assert_eq!(snapshot(&root), before, "preview changed the rehearsal");
            serde_json::from_str(&check(out, code)).unwrap()
        };
        for dir in [&root, &alias] {
            assert_eq!(ask(dir, &[], 0)["phase"], "legacy");
        }
        // Every other relative path is still refused, and so is a link.
        for path in ["relay/..", "..", "./", "././", "missing"] {
            let found = ask(&root, &["--workspace", path], 1);
            assert_eq!(found["error"], "non_canonical", "{path}");
            assert!(found["advice"].as_str().unwrap().contains("absolute path"));
        }
        let found = ask(&root, &["--workspace", alias.to_str().unwrap()], 1);
        assert_eq!(found["error"], "non_canonical");
    }
}
