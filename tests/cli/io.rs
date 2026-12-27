use super::*;

// Discovery must leave the entire tree intact, including on a failed probe.
fn query(root: &Path, args: &[&str], code: i32) -> Value {
    let before = snapshot(root);
    let out = achan(root)
        .env("HOME", root)
        .env("PATH", root)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(snapshot(root), before);
    serde_json::from_str(&check(out, code)).unwrap()
}

fn operation<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["name"] == name)
        .unwrap()
}

#[test]
fn lists_all_providers_without_settings_or_runnable_operations() {
    let tmp = fixture();
    let root = tmp.path();
    let result = query(root, &["io", "list"], 0);
    let reports = result["providers"].as_array().unwrap();
    let mut names = Vec::new();
    for report in reports {
        let provider = report["provider"].as_str().unwrap();
        names.push(provider);
        assert_eq!(report["state"], "missing_config");
        let operations = report["operations"].as_array().unwrap();
        assert!(!operations.is_empty());
        for op in operations {
            assert_eq!(op["declared"], false);
            assert_eq!(op["implemented"], cfg!(unix) && op["live_route"] == "tool");
            assert_eq!(op["authorized"], false);
            assert_eq!(op["runnable"], false);
        }
    }
    names.sort_unstable();
    assert_eq!(names, ["gws", "kakao", "mso", "telegram"]);
    let doctor = query(root, &["doctor", "--provider", "telegram"], 1);
    assert_eq!(doctor["ok"], false);
    assert_eq!(doctor["state"], "missing_config");
}

#[test]
fn primary_sections_replace_split_sections_and_management_only_scopes_collection() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let main = root.join("workspace.config.yaml");
    fs::write(&main, "{}").unwrap();
    let split = root.join("_meta/config");
    fs::create_dir_all(&split).unwrap();
    fs::write(
        split.join("io.yaml"),
        r#"io:
  providers:
    kakao:
      skill: io-kakao
      enabled: true
      relay_root: SYNTHETIC_SECRET
      capabilities: [message.scan]
    gws: {enabled: true, skill: io-gws, capabilities: [gmail.read]}
"#,
    )
    .unwrap();
    fs::write(
        split.join("inbox.yaml"),
        r#"inbox:
  root: inbox
  channels:
    SYNTHETIC_SECRET: {provider: kakao, kind: message}
    other: {provider: gws, kind: mail}
"#,
    )
    .unwrap();
    fs::write(
        split.join("channels.yaml"),
        r#"channels:
  managed:
    kakao:
      mode: relay-owned
      surfaces:
        - {name: SYNTHETIC_BODY, enabled: true}
        - {name: SYNTHETIC_SECRET, enabled: false}
"#,
    )
    .unwrap();
    let describe = || query(root, &["io", "describe", "kakao"], 0);
    let managed = describe();
    assert_eq!(managed["state"], "readiness_unknown");
    assert_eq!(managed["managed_surfaces"], 1);
    assert_eq!(managed["inbox_channels"], 1);
    assert_eq!(operation(&managed, "message.scan")["declared"], true);
    assert_eq!(operation(&managed, "message.send")["declared"], false);

    fs::write(&main, "channels: {managed: {}}\n").unwrap();
    let manual = describe();
    assert_eq!(manual["managed_surfaces"], 0);
    assert_eq!(manual["inbox_channels"], 1);
    assert_eq!(manual["operations"], managed["operations"]);

    fs::write(
        &main,
        "io: {providers: {kakao: {enabled: false, skill: io-kakao}}}\ninbox: {channels: {}}\n",
    )
    .unwrap();
    let disabled = describe();
    assert_eq!(disabled["state"], "disabled");
    assert_eq!(disabled["inbox_channels"], 0);
    assert_eq!(operation(&disabled, "message.scan")["runnable"], false);
    let omitted = query(root, &["io", "describe", "gws"], 0);
    assert_eq!(omitted["state"], "missing_config");
}

#[test]
fn managed_group_counts_include_provider_and_chat_surfaces_once() {
    let tmp = fixture();
    let root = tmp.path();
    fs::write(
        root.join("workspace.config.yaml"),
        r#"channels:
  managed:
    gws: {surfaces: [{id: drive, enabled: true}, {id: ignored, enabled: false}]}
    gchat: {surfaces: [{id: SYNTHETIC_SECRET, enabled: true}]}
    mso: {surfaces: [{id: mailbox, enabled: true}]}
    teams: {surfaces: [{id: chat, enabled: true}, {id: channel, enabled: true}]}
    telegram: {enabled: false, surfaces: [{id: -42, enabled: true}]}
    kakao: {mode: disabled, surfaces: [{name: SYNTHETIC_BODY, enabled: true}]}
"#,
    )
    .unwrap();
    for (provider, count) in [("gws", 2), ("mso", 3), ("telegram", 0), ("kakao", 0)] {
        let report = query(root, &["io", "describe", provider], 0);
        assert_eq!(report["managed_surfaces"], count, "{provider}");
    }
}

#[test]
fn managed_group_diagnostics_and_collection_use_the_same_recording() {
    use super::read::{case, isolated, run};
    use serde_json::json;

    for (operation, group, other) in [
        ("drive.download", "gws", "gchat"),
        ("mail.read", "mso", "teams"),
        ("teams.chat.list", "teams", "mso"),
    ] {
        let recording = case(operation);
        let provider = recording["source"]["provider"].as_str().unwrap();
        let tmp = isolated(std::slice::from_ref(&recording));
        let root = tmp.path();
        let file = root.join("workspace.config.yaml");
        let mut config: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let active = config["channels"]["managed"][group].clone();
        let mut disabled = active.clone();
        disabled["enabled"] = json!(false);
        // An enabled sibling contributes to the provider total, but cannot
        // authorize this source even when its resource ID is identical.
        for (managed, count) in [
            (json!({}), 0),
            (json!({(group):disabled}), 0),
            (json!({(other):active}), 1),
        ] {
            config["channels"]["managed"] = managed;
            fs::write(&file, config.to_string()).unwrap();
            let report = query(root, &["io", "describe", provider], 0);
            assert_eq!(report["managed_surfaces"], count, "{operation}");
            let denied = run(root, &["collect", "all"], 1);
            assert_eq!(denied["error"], "excluded", "{operation}");
            assert_eq!(denied["launches"], 0);
            assert!(!root.join("inbox").exists());
        }
        config["channels"]["managed"] = json!({(group):active});
        fs::write(&file, config.to_string()).unwrap();
        let report = query(root, &["io", "describe", provider], 0);
        assert_eq!(report["managed_surfaces"], 1, "{operation}");
        let collected = run(root, &["collect", "all"], 0);
        assert_eq!(collected["launches"], 1);
        assert_eq!(collected["sources"][0]["added"], 1);
    }
}

#[test]
fn mismatched_skill_and_missing_scope_cannot_launch_a_command() {
    let tmp = fixture();
    let root = tmp.path();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let canary = root.join(SECRET);
        fs::write(&canary, "#!/bin/sh\n: > launched\nexit 73\n").unwrap();
        fs::set_permissions(canary, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(
        root.join("workspace.config.yaml"),
        r#"io:
  providers:
    gws: {enabled: true, skill: io-mso, gws_binary: ./SYNTHETIC_SECRET, capabilities: [gmail.read]}
    mso:
      enabled: true
      skill: io-mso
      command: ./SYNTHETIC_SECRET
      accounts: {SYNTHETIC_BODY: {id: "synthetic-id:0042"}}
      capabilities: [mail.read, mail.send, SYNTHETIC_SECRET]
      granted_scopes: [Mail.ReadBasic]
"#,
    )
    .unwrap();
    let list = query(root, &["io", "list"], 0);
    assert_eq!(list["providers"].as_array().unwrap().len(), 4);
    let denied = query(root, &["io", "describe", "gws"], 0);
    assert_eq!(denied["state"], "invalid_alias");
    assert_eq!(operation(&denied, "gmail.read")["runnable"], false);
    let report = query(root, &["doctor", "--provider", "mso"], 1);
    assert_eq!(report["ok"], false);
    let read = operation(&report, "mail.read");
    assert_eq!(read["declared"], true);
    assert_eq!(read["implemented"], false);
    assert_eq!(read["runnable"], false);
    let send = operation(&report, "mail.send");
    assert_eq!(send["state"], "missing_scope");
    assert_eq!(send["declared"], true);
    assert_eq!(send["authorized"], false);
    assert_eq!(send["implemented"], cfg!(unix));
    assert_eq!(send["runnable"], false);
}

#[test]
fn invalid_provider_and_malformed_config_return_redacted_errors() {
    let tmp = fixture();
    let root = tmp.path();
    for args in [["io", "describe", SECRET], ["doctor", "--provider", BODY]] {
        let error = query(root, &args, 1);
        assert_eq!(error["ok"], false);
        assert_eq!(error["error"], "unknown_provider");
    }
    fs::write(root.join("workspace.config.yaml"), "io: [SYNTHETIC_BODY").unwrap();
    let error = query(root, &["io", "list"], 1);
    assert_eq!(error["ok"], false);
    assert_eq!(error["error"], "invalid_config");
}

#[test]
fn discovery_help_and_invalid_invocations_do_not_open_a_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for args in [
        vec!["io", "--help"],
        vec!["io", "describe", "--help"],
        vec!["help", "io", "list"],
    ] {
        let output = check(achan(root).args(args).output().unwrap(), 0);
        assert!(output.contains("describe") && output.contains("list"));
    }
    for args in [
        vec!["io", "describe"],
        vec!["io", "read", SECRET],
        vec!["doctor", "--receipts", "--provider", SECRET, "--json"],
    ] {
        check(achan(root).args(args).output().unwrap(), 2);
    }
    assert!(snapshot(root).is_empty());
}

#[test]
fn primary_null_and_empty_sections_never_fall_back() {
    let tmp = fixture();
    let root = tmp.path();
    let split = root.join("_meta/config");
    fs::create_dir_all(&split).unwrap();
    fs::write(split.join("io.yaml"), "io: [SYNTHETIC_SECRET").unwrap();
    for yaml in ["io: null", "io: {}", "io: {providers: {}}"] {
        fs::write(root.join("workspace.config.yaml"), yaml).unwrap();
        let report = query(root, &["io", "describe", "gws"], 0);
        assert_eq!(report["state"], "missing_config");
        assert_eq!(report["sources"]["io"], "primary");
    }
}

#[cfg(unix)]
#[test]
fn links_to_configuration_are_refused_and_credential_references_are_inert() {
    use std::os::unix::fs::symlink;
    let tmp = fixture();
    let root = tmp.path();
    let split = root.join("_meta/config");
    fs::create_dir_all(&split).unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("io.yaml"), "io: {}").unwrap();
    symlink(outside.path().join("io.yaml"), split.join("io.yaml")).unwrap();
    fs::write(root.join("workspace.config.yaml"), "{}").unwrap();
    let error = query(root, &["io", "list"], 1);
    assert_eq!(error["error"], "invalid_config");
    fs::write(root.join("workspace.config.yaml"), "io: {providers: {telegram: {enabled: true, capabilities: [session.read], secrets: {session: SYNTHETIC_SECRET}}}}").unwrap();
    let output = check(
        achan(root)
            .args(["io", "describe", "telegram"])
            .output()
            .unwrap(),
        0,
    );
    assert!(output.contains("session.read"));
    fs::remove_file(root.join("workspace.config.yaml")).unwrap();
    symlink(
        outside.path().join("io.yaml"),
        root.join("workspace.config.yaml"),
    )
    .unwrap();
    assert_eq!(query(root, &["io", "list"], 1)["error"], "invalid_config");
}

#[test]
fn relay_configuration_is_required_only_for_bus_operations() {
    let tmp = fixture();
    let root = tmp.path();
    for field in ["", "relay_root: '   ',"] {
        fs::write(root.join("workspace.config.yaml"), format!(
            "io:\n  providers:\n    kakao: {{enabled: true, {field} capabilities: [message.scan, export.import, message.send, attachment.send]}}"
        )).unwrap();
        let report = query(root, &["io", "describe", "kakao"], 0);
        for op in ["message.scan", "message.send"] {
            assert_eq!(operation(&report, op)["state"], "missing_config");
        }
        assert_eq!(
            operation(&report, "export.import")["state"],
            "readiness_unknown"
        );
        assert_eq!(
            operation(&report, "attachment.send")["state"],
            "unsupported"
        );
    }
}

#[test]
fn sharepoint_download_recognizes_either_scope_without_authorizing_it() {
    let tmp = fixture();
    let root = tmp.path();
    for (scope, state) in [
        ("AllSites.Read", "readiness_unknown"),
        ("Sites.Read.All", "readiness_unknown"),
        ("Chat.Read", "missing_scope"),
    ] {
        fs::write(root.join("workspace.config.yaml"), format!(
            "io:\n  providers:\n    mso: {{enabled: true, capabilities: [sharepoint.download], granted_scopes: [{scope}]}}"
        )).unwrap();
        let report = query(root, &["doctor", "--provider", "mso"], 1);
        assert_eq!(report["state"], state);
        let op = operation(&report, "sharepoint.download");
        assert_eq!(op["state"], state);
        assert_eq!(op["authorized"], false);
    }
}

#[test]
fn old_and_omitted_skill_names_choose_identical_live_routes_without_authority() {
    let tmp = fixture();
    let root = tmp.path();
    for provider in achan_core::io::Provider::ALL {
        let key = provider.as_str();
        let first = provider.operations()[0].name;
        let describe = |setting: &str| {
            fs::write(root.join("workspace.config.yaml"),format!(
                "io: {{providers: {{{key}: {{enabled: true, capabilities: [{first}], {setting}}}}}}}\ninbox: {{channels: {{local: {{provider: {key}, {setting}}}}}}}")).unwrap();
            query(root, &["io", "describe", key], 0)
        };
        let normal = describe("");
        assert_eq!(normal, describe(&format!("skill: io-{key}")));
        assert_eq!(describe("skill: achan-fetch")["state"], "invalid_alias");
        assert_eq!(describe("skill: io-other")["state"], "invalid_alias");
        for op in normal["operations"].as_array().unwrap() {
            let outbound = matches!(
                (key, op["name"].as_str().unwrap()),
                ("gws", "gmail.draft" | "gmail.send")
                    | ("mso", "mail.draft" | "mail.send" | "teams.chat.send")
                    | ("telegram", "message.send" | "bot.notify")
            );
            assert_eq!(op["live_route"], if outbound { "tool" } else { "skill" });
            assert!(!op["next"].as_str().unwrap().is_empty());
            assert_eq!(op["authorized"], false);
            assert_eq!(op["runnable"], false);
        }
    }
}

#[test]
fn each_live_operation_has_one_exact_reference_and_scope_basis() {
    use achan_core::io::Provider;
    use std::collections::BTreeSet;
    for provider in Provider::ALL {
        let file = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../skills/shared")
            .join(format!("{}.md", provider.as_str()));
        let table = fs::read_to_string(file).unwrap();
        let mut names = BTreeSet::new();
        for row in table.lines().filter(|line| line.starts_with("| `")) {
            let columns: Vec<_> = row.trim_matches('|').split('|').map(str::trim).collect();
            assert_eq!(columns.len(), 7, "{row}");
            assert!(columns.iter().all(|field| !field.is_empty()));
            let name = columns[0].trim_matches('`');
            assert!(names.insert(name), "Duplicate operation {name}");
            let op = provider
                .resolve(name)
                .unwrap_or_else(|| panic!("Unknown operation {name}"));
            assert_eq!(op.name, name);
            if name == "sharepoint.download" {
                assert!(columns[1].contains("--asFile") && columns[1].contains("--path "));
            }
            assert_eq!(
                columns[1] == "`achan send --external`",
                provider.outbound(name),
                "{name}"
            );
            if !op.required_scopes.is_empty() || !op.any_of_scopes.is_empty() {
                let expected = if op.required_scopes.is_empty() {
                    op.any_of_scopes.join(" or ")
                } else {
                    op.required_scopes.join(" + ")
                };
                assert_eq!(columns[2], expected, "{name}");
                assert_eq!(
                    columns[3],
                    if op.inferred_scopes {
                        "inferred"
                    } else {
                        "confirmed"
                    },
                    "{name}"
                );
            }
            if op.route != achan_core::io::Route::Provider {
                assert_eq!(columns[5], "0", "{name}");
            }
        }
        assert_eq!(
            names,
            provider.operations().iter().map(|op| op.name).collect()
        );
    }
}

#[test]
fn focused_discovery_canonicalizes_once_and_never_dispatches() {
    let tmp = fixture();
    let root = tmp.path();
    let args = ["io", "describe", "gws", "--operation"];
    let full = query(root, &args[..3], 0);
    let focused = query(
        root,
        &[&args[..], &["gmail.attachment.download"]].concat(),
        0,
    );
    assert_eq!(focused["operations"].as_array().unwrap().len(), 1);
    assert_eq!(
        &focused["operations"][0],
        operation(&full, "gmail.attachment_download")
    );
    assert_eq!(focused["operations"][0]["runnable"], false);
    assert_eq!(focused["truncated"], false);
    assert!(focused.to_string().len() < full.to_string().len());
    assert_eq!(
        query(root, &[&args[..], &["mail.read"]].concat(), 1)["reason"],
        "unknown_operation"
    );
}
