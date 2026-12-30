use super::*;

fn isolated() -> (TempDir, PathBuf) {
    let tmp = fixture();
    let root = tmp.path().canonicalize().unwrap();
    fs::create_dir(root.join("local")).unwrap();
    fs::create_dir(root.join("bus")).unwrap();
    fs::write(root.join(".achan-relay"), b"achan-relay-fixture/v1\n").unwrap();
    fs::write(
        root.join("local/runtime.json"),
        include_bytes!("../fixtures/relay/runtime.json"),
    )
    .unwrap();
    (tmp, root)
}

fn invoke(root: &Path, args: &[&str], code: i32) -> String {
    let out = achan(root)
        .env_clear()
        .env("HOME", root)
        .env("PATH", root)
        .arg("--workspace")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    for bytes in [&out.stdout, &out.stderr] {
        let text = String::from_utf8_lossy(bytes);
        for marker in [
            "PRIVATE_",
            "Fixture A",
            "fixture-alpha",
            "fixture-source",
            "sample.txt",
        ] {
            assert!(!text.contains(marker), "private relay output");
        }
        assert!(!text.contains(root.to_string_lossy().as_ref()));
    }
    check(out, code)
}

#[test]
fn only_the_live_feature_turns_on_the_live_reader() {
    let cli = include_str!("../../crates/achan-cli/Cargo.toml");
    let line = cli
        .lines()
        .find(|line| line.starts_with("achan-relay-kakao = "))
        .unwrap();
    assert!(line.contains("features = [\"fixture\"]"), "{line}");
    assert!(!cli.contains("default = ["));
    assert!(cli.contains("\nlive = [\"relay\", \"achan-relay-kakao?/live\"]\n"));
    assert_eq!(cli.matches("achan-relay-kakao").count(), 4);
    let relay = include_str!("../../crates/achan-relay-kakao/Cargo.toml");
    assert!(relay.contains("\ndefault = []\nfixture = []\n"));
    assert!(relay.contains("\nlive = [\"dep:signal-hook\"]\n"));
    let release = include_str!("../../.github/workflows/release.yml");
    assert!(!release.contains("features"));
    // What cargo resolves, since another package could turn a feature on. The
    // release builds the command alone or with the whole workspace.
    let resolved = |scope: &[&str], features: &str| {
        let out = Command::new(env!("CARGO"))
            .args(["tree", "--locked", "--offline"])
            .args(scope)
            .args(["--features", features, "-e", "normal,build"])
            .args(["--prefix", "none", "-f", "{p} [{f}]"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        let tree = String::from_utf8(out.stdout).unwrap();
        assert!(tree.lines().any(|line| line.starts_with("achan-cli ")));
        let relay = tree.lines().find(|l| l.starts_with("achan-relay-kakao "));
        relay.map(|line| line[line.find('[').unwrap()..].to_owned())
    };
    let (command, workspace) = (&["-p", "achan-cli"][..], &["--workspace"][..]);
    assert_eq!(resolved(command, ""), None);
    assert_eq!(resolved(workspace, "").as_deref(), Some("[default]"));
    #[cfg(target_os = "macos")]
    for scope in [command, workspace] {
        let relay = resolved(scope, "relay");
        assert_eq!(relay.as_deref(), Some("[default,fixture]"));
        let live = resolved(scope, "live");
        assert_eq!(live.as_deref(), Some("[default,fixture,live]"));
    }
}

#[test]
fn ordinary_commands_do_not_activate_the_relay() {
    let (_tmp, root) = isolated();
    let before = snapshot(&root);
    let manifest = invoke(&root, &["manifest", "--json"], 0);
    assert!(!manifest.contains("relay"));
    invoke(&root, &["status", "--json"], 0);
    invoke(&root, &["doctor", "--json"], 0);
    invoke(&root, &["io", "list", "--json"], 0);
    invoke(&root, &["relay", "kakao", "send", SECRET], 2);
    assert_eq!(snapshot(&root), before);
}

#[cfg(not(all(feature = "relay", target_os = "macos")))]
#[test]
fn portable_build_has_no_relay_commands() {
    let (_tmp, root) = isolated();
    let before = snapshot(&root);
    assert!(!invoke(&root, &["--help"], 0).contains("relay kakao"));
    for action in ["doctor", "status", "once", "run", "pause", "resume"] {
        invoke(&root, &["relay", "kakao", action, "--json"], 2);
    }
    assert_eq!(snapshot(&root), before);
}

#[cfg(all(feature = "relay", target_os = "macos"))]
mod macos {
    use super::*;

    fn action(root: &Path, name: &str, code: i32) -> Value {
        let text = invoke(root, &["relay", "kakao", name, "--json"], code);
        let reply: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(reply["ok"], code == 0);
        if code == 0 {
            // A request that waits says nothing about the state.
            let waits = reply.get("requested").is_some();
            assert!(waits || reply["send_enabled"] == false, "{reply}");
        } else {
            assert!(reply["advice"].as_str().is_some_and(|s| !s.is_empty()));
        }
        reply
    }

    #[test]
    fn exhausted_run_repeats_the_last_unresolved_preflight_error() {
        let (_tmp, root) = isolated();
        let file = root.join("local/runtime.json");
        let mut data: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        data["ticks"].as_array_mut().unwrap().truncate(1);
        data["ticks"][0]["scans"][0]["observation"]["protected_dialog"] = Value::Bool(true);
        fs::write(file, data.to_string()).unwrap();
        for _ in 0..2 {
            assert_eq!(action(&root, "run", 1)["error"], "protected");
        }
        assert_eq!(action(&root, "status", 0)["failed_rooms"], 1);
    }

    /// Whatever this build does with the answer.
    #[test]
    fn a_consent_that_is_no_plain_yes_or_no_is_refused() {
        let (_tmp, root) = isolated();
        let file = root.join("local/runtime.json");
        let mut data: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        for (answer, code) in [(Value::from("yes"), 1), (Value::from(false), 0)] {
            data["rooms"][0]["read_allowed"] = answer;
            fs::write(&file, data.to_string()).unwrap();
            let reply = action(&root, "status", code);
            assert!(code == 0 || reply["error"] == "recording", "{reply}");
        }
    }

    #[test]
    fn panel_requires_local_fixture_credentials_before_binding() {
        let (_tmp, root) = isolated();
        let text = invoke(&root, &["relay", "kakao", "panel", "8765", "--json"], 1);
        let reply: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(reply["error"], "operator_token");
        assert!(!root.join("local/progress.json").exists());
    }

    #[test]
    fn explicit_relay_commands_use_only_the_marked_fixture() {
        let (_tmp, root) = isolated();
        let before = snapshot(&root);
        let help = invoke(&root, &["relay", "kakao", "--help"], 0);
        assert!(help.contains("doctor") && help.contains("resume"));
        invoke(&root, &["relay", "kakao"], 2);
        assert_eq!(snapshot(&root), before);
        action(&root, "doctor", 0);
        action(&root, "status", 0);
        assert!(!root.join("bus/messages").exists());
        assert_eq!(action(&root, "pause", 0)["paused"], true);
        assert_eq!(action(&root, "status", 0)["paused"], true);
        let manual = action(&root, "once", 0);
        assert_eq!(manual["messages"], 1);
        assert_eq!(manual["content_differences"], 0);
        assert_eq!(manual["paused"], true);
        assert_eq!(action(&root, "resume", 0)["paused"], false);
        action(&root, "run", 0);
        assert!(root.join("bus/status/relay.json").is_file());
        let text = invoke(&root, &["relay", "kakao", "status"], 0);
        assert!(text.contains("Messages") && text.contains("Send enabled"));
        assert!(text.contains("Content differences"));
    }

    /// Its settings name no helper, so no command can start one.
    fn live() -> (TempDir, PathBuf) {
        let (tmp, root) = isolated();
        let file = root.join("local/runtime.json");
        let mut data: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        data["schema"] = Value::from("achan-relay-runtime/v2");
        data.as_object_mut().unwrap().remove("ticks").unwrap();
        data["live"] = Value::Object(Default::default());
        for room in data["rooms"].as_array_mut().unwrap() {
            room["read_allowed"] = Value::from(true);
        }
        fs::write(file, data.to_string()).unwrap();
        fs::write(root.join(".achan-relay"), b"achan-relay-live/v1\n").unwrap();
        (tmp, root)
    }

    /// Also when another package of the build turns the library feature on.
    #[cfg(not(feature = "live"))]
    #[test]
    fn a_live_root_starts_no_command_of_this_build() {
        let (_tmp, root) = live();
        let before = snapshot(&root);
        for name in ["doctor", "status", "once", "run", "pause", "resume"] {
            assert_eq!(action(&root, name, 1)["error"], "marker");
        }
        let text = invoke(&root, &["relay", "kakao", "panel", "8765", "--json"], 1);
        assert!(text.contains("\"marker\""));
        assert_eq!(snapshot(&root), before);
    }

    #[cfg(feature = "live")]
    #[test]
    fn a_live_root_takes_the_commands_of_a_live_build() {
        let (_tmp, root) = live();
        let help = invoke(&root, &["relay", "kakao", "--help"], 0);
        assert!(help.contains("real app") && !help.contains("fixture driver"));
        let before = snapshot(&root);
        assert_eq!(action(&root, "status", 0)["heartbeat_at"], "");
        let text = invoke(&root, &["relay", "kakao", "panel", "8765", "--json"], 1);
        assert!(text.contains("\"marker\"") && text.contains("live relay root"));
        assert_eq!(action(&root, "doctor", 1)["error"], "helper");
        assert_eq!(snapshot(&root), before);
        assert_eq!(action(&root, "pause", 0)["paused"], true);
        assert_eq!(action(&root, "once", 1)["error"], "helper");
        assert_eq!(action(&root, "status", 0)["paused"], true);
        assert_eq!(action(&root, "resume", 0)["paused"], false);
        let text = invoke(&root, &["relay", "kakao", "status"], 0);
        assert!(text.contains("live") && !text.contains("fixture"));
        assert!(!root.join("bus/messages").exists());
    }

    /// It names no helper, so the loop only waits between its tries.
    #[cfg(feature = "live")]
    #[test]
    fn a_live_run_takes_requests_and_ends_when_it_is_asked_to() {
        use std::time::{Duration, Instant};
        let (_tmp, root) = live();
        let workspace = root.to_str().unwrap();
        let mut run = Command::new(env!("CARGO_BIN_EXE_achan"))
            .args(["--workspace", workspace, "relay", "kakao", "run", "--json"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        while action(&root, "status", 0)["heartbeat_at"] == "" && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        for name in ["pause", "resume", "pause"] {
            let asked = action(&root, name, 0);
            assert_eq!(asked["requested"], name);
            assert!(asked.get("paused").is_none(), "{asked}");
        }
        let text = invoke(&root, &["relay", "kakao", "pause"], 0);
        assert!(text.contains("Requested") && !text.contains("Paused"));
        assert_eq!(action(&root, "once", 1)["error"], "busy");
        let sent = Command::new("/bin/kill").arg(run.id().to_string()).status();
        assert!(sent.unwrap().success());
        while run.try_wait().unwrap().is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = run.kill();
        let ended = run.wait_with_output().unwrap();
        assert!(ended.status.success(), "{ended:?}");
        let health: Value = serde_json::from_slice(&ended.stdout).unwrap();
        assert_eq!(health["ok"], true);
        // Whatever the loop did not apply waits for the next command.
        action(&root, "once", 1);
        assert_eq!(action(&root, "status", 0)["paused"], true);
        assert_eq!(action(&root, "resume", 0)["paused"], false);
    }

    #[cfg(feature = "live")]
    #[test]
    fn a_live_root_names_what_to_check_there() {
        let (_tmp, root) = live();
        let link = root.join("local/control.json");
        std::os::unix::fs::symlink(root.join("local/runtime.json"), &link).unwrap();
        let refused = action(&root, "once", 1);
        assert_eq!(refused["error"], "isolation");
        assert!(refused["advice"].as_str().unwrap().contains("YYYY-MM-DD"));
        // The next direct command drops it, wherever it was left.
        assert_eq!(action(&root, "pause", 0)["paused"], true);
        fs::write(&link, "{").unwrap();
        assert_eq!(action(&root, "run", 1)["error"], "request");
        assert_eq!(action(&root, "resume", 0)["paused"], false);
        assert_eq!(action(&root, "once", 1)["error"], "helper");
    }

    #[cfg(feature = "live")]
    #[test]
    fn a_live_root_asks_for_the_consent_of_each_room() {
        let (_tmp, root) = live();
        let file = root.join("local/runtime.json");
        let mut data: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let mut second = data["rooms"][0].clone();
        for (key, value) in [
            ("name", "Fixture B"),
            ("chat_id", "other"),
            ("slug", "beta"),
        ] {
            second[key] = Value::from(value);
        }
        data["rooms"].as_array_mut().unwrap().push(second);
        let settings = data.to_string();
        data["rooms"][1]
            .as_object_mut()
            .unwrap()
            .remove("read_allowed");
        fs::write(&file, data.to_string()).unwrap();
        // The settings name no helper either, which hides nothing.
        let refused = action(&root, "once", 1);
        assert_eq!(refused["error"], "registry");
        let advice = refused["advice"].as_str().unwrap();
        assert!(advice.contains("read_allowed") && advice.contains("new root"));
        // The answer can change in a root that was started, the list cannot.
        data["rooms"][1]["managed"] = Value::from(false);
        fs::write(&file, data.to_string()).unwrap();
        assert_eq!(action(&root, "once", 1)["error"], "conflict");
        data["rooms"][0]["managed"] = Value::from(false);
        fs::write(&file, data.to_string()).unwrap();
        let refused = action(&root, "once", 1);
        assert_eq!(refused["error"], "registry");
        let advice = refused["advice"].as_str().unwrap();
        assert!(advice.contains("At least one room must be managed"));
        fs::write(&file, settings).unwrap();
        assert_eq!(action(&root, "once", 1)["error"], "helper");
    }

    #[cfg(feature = "live")]
    #[test]
    fn a_live_root_names_what_to_do_after_its_settings_changed() {
        let (_tmp, root) = live();
        action(&root, "pause", 0);
        let file = root.join("local/runtime.json");
        let mut data: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        data["schedule"] = serde_json::json!({"mode":"daily", "at":"11:00"});
        fs::write(file, data.to_string()).unwrap();
        let refused = action(&root, "once", 1);
        assert_eq!(refused["error"], "conflict");
        let advice = refused["advice"].as_str().unwrap();
        assert!(advice.contains("local/progress.json"), "{advice}");
        assert!(!refused.to_string().contains(root.to_str().unwrap()));
    }

    /// The recording stays usable in a build that can also read the real app.
    #[cfg(feature = "live")]
    #[test]
    fn a_fixture_never_starts_the_live_reader() {
        let (_tmp, root) = isolated();
        let text = invoke(&root, &["relay", "kakao", "status"], 0);
        assert!(text.contains("fixture"));
        assert_eq!(action(&root, "run", 0)["messages"], 1);
    }

    #[test]
    fn status_counts_content_differences_without_disclosing_the_record() {
        let (_tmp, root) = isolated();
        action(&root, "resume", 0);
        let path = root.join("bus/messages/alpha/2026-01-10/114000-2a53a97b.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut prior: Value = serde_json::from_slice(include_bytes!(
            "../fixtures/io/kakao/bus/messages/alpha/2026-01-10/114000-2a53a97b.json"
        ))
        .unwrap();
        prior["message"]["text"] = Value::from("PRIVATE_DIFFERENCE");
        let bytes = serde_json::to_vec_pretty(&prior).unwrap();
        fs::write(&path, &bytes).unwrap();
        let health = action(&root, "once", 0);
        assert_eq!(health["messages"], 0);
        assert_eq!(health["content_differences"], 1);
        assert_eq!(action(&root, "status", 0)["content_differences"], 1);
        assert!(fs::read(path).unwrap() == bytes);
    }

    #[test]
    fn relay_rejects_redirected_and_unmarked_roots_before_publication() {
        let (_tmp, root) = isolated();
        let links = tempfile::tempdir().unwrap();
        let alias = links.path().canonicalize().unwrap().join("alias");
        std::os::unix::fs::symlink(root.parent().unwrap(), &alias).unwrap();
        let linked = alias.join(root.file_name().unwrap());
        let before = snapshot(&root);
        assert_eq!(action(&linked, "once", 1)["error"], "non_canonical");
        assert_eq!(snapshot(&root), before);
        fs::remove_file(root.join(".achan-relay")).unwrap();
        let before = snapshot(&root);
        assert_eq!(action(&root, "run", 1)["error"], "marker");
        assert_eq!(snapshot(&root), before);
    }
}
