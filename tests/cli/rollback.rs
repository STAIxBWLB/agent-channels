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
        // Changing ownership is a library rehearsal, never a command.
        for action in ["takeover", "rollback", "collect"] {
            ask(&root, &[action], 2);
        }
    }

    #[test]
    fn rollback_export_command_writes_one_new_checkpoint_or_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, root) = rehearsal();
        let rooms = root.join("rooms.json");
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
                json!({"schema":"kakao-cycle/v1","last_ended":ended}),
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
            let args: Vec<_> = args.iter().map(String::as_str).chain(more.iter().copied());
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
        assert_eq!(error(existing.to_str().unwrap()), "conflict");

        let out = root.join("out.json");
        let marker = copy.join("state/files.json");
        fs::write(&marker, r#"{"dropped":["PRIVATE_ROOM"]}"#).unwrap();
        assert!(refused(out.to_str().unwrap(), &[]).contains("file_pending"));
        fs::remove_file(marker).unwrap();

        let done = achan(&root)
            .args(["relay", "kakao"])
            .args(args(out.to_str().unwrap()))
            .arg("--json")
            .output()
            .unwrap();
        let found: Value = serde_json::from_str(&check(done, 0)).unwrap();
        assert_eq!(
            (&found["ok"], &found["written"]),
            (&json!(true), &json!(true))
        );
        // The written file is what the preview reads.
        fs::rename(&out, &existing).unwrap();
        fs::copy(&rooms, root.join("relay/local/runtime.json")).unwrap();
        assert_eq!(reply(&root, 0)["blockers"], json!([]));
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
