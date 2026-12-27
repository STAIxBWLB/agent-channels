#![cfg(unix)]
use super::*;
use sha2::{Digest, Sha256};
use std::os::unix::fs::{PermissionsExt, symlink};

fn invoke(root: &Path, args: &[&str], code: i32) -> Value {
    let output = achan(root)
        .env("HOME", root)
        .env_remove("AGENTHUB_HOME")
        .env_remove("SKILL_PYTHON")
        .env("PATH", root.join("bin"))
        .arg("tools")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    let data: Value = serde_json::from_str(&check(output, code)).unwrap();
    assert_eq!(data["ok"], code == 0);
    assert!(!data.to_string().contains(root.to_str().unwrap()));
    data
}

#[test]
fn scoped_inventory_never_executes_candidates_or_opens_accounts() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    for name in ["m365", "gws", "node", "bash", "python3"] {
        let file = bin.join(name);
        fs::write(&file, "#!/bin/sh\necho started > launched\n").unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(root.join("workspace.config.yaml"), "[").unwrap();
    let before = snapshot(root);
    let report = invoke(root, &["check"], 0);
    assert_eq!(report["truncated"], false);
    assert_eq!(report["authorized"], false);
    assert_eq!(report["runnable"], false);
    let rows = report["tools"].as_array().unwrap();
    for (provider, name) in [("mso", "m365"), ("gws", "gws"), ("telegram", "bash")] {
        assert!(rows.iter().any(|r| r["provider"] == provider
            && r["command"] == name
            && r["status"] == "present"));
    }
    assert_eq!(report["requirements"][0]["status"], "unchecked");
    assert_eq!(report["requirements"][1]["status"], "built_in");
    let mso = invoke(root, &["check", "--provider", "mso"], 0);
    assert!(!mso.to_string().contains("telegram"));
    assert_eq!(
        invoke(root, &["check", "--provider", "other"], 1)["reason"],
        "unknown_provider"
    );
    assert_eq!(before, snapshot(root));
    fs::set_permissions(bin.join("m365"), fs::Permissions::from_mode(0o600)).unwrap();
    let check_mso = || invoke(root, &["check", "--provider", "mso"], 1);
    assert_eq!(check_mso()["tools"][0]["status"], "not_executable");
    fs::remove_file(bin.join("m365")).unwrap();
    assert_eq!(check_mso()["tools"][0]["status"], "missing");
    fs::remove_file(bin.join("node")).unwrap();
    invoke(root, &["check", "--provider", "gws"], 0);
    let shared = root.join(".agenthub/skills/env/current/.venv/bin");
    fs::create_dir_all(&shared).unwrap();
    fs::rename(bin.join("python3"), shared.join("python3")).unwrap();
    invoke(root, &["check", "--provider", "telegram"], 0);
    fs::rename(bin.join("gws"), bin.join("run.js")).unwrap();
    symlink("run.js", bin.join("gws")).unwrap();
    assert_eq!(
        invoke(root, &["check", "--provider", "gws"], 1)["tools"][0]["status"],
        "missing_binary"
    );
    fs::create_dir(bin.join("bin")).unwrap();
    fs::copy(bin.join("run.js"), bin.join("bin/gws")).unwrap();
    let npm = invoke(root, &["check", "--provider", "gws"], 1);
    assert_eq!(npm["tools"][0]["status"], "present");
    assert_eq!(npm["tools"][1]["command"], "node");
    assert_eq!(npm["tools"][1]["status"], "missing");
    assert!(!root.join("launched").exists());
}

#[test]
fn operator_files_are_inert_exact_and_refuse_conflicts() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let export = |code| invoke(root, &["export", "./bundle"], code);
    let report = export(0);
    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    for row in files {
        let name = row["name"].as_str().unwrap();
        let item = root.join("bundle").join(name);
        assert_eq!(fs::metadata(&item).unwrap().permissions().mode() & 0o111, 0);
        let bytes = fs::read(item).unwrap();
        assert_eq!(bytes, fs::read(src.join(name)).unwrap());
        assert_eq!(row["sha256"], format!("{:x}", Sha256::digest(bytes)));
    }
    assert!(!root.join("operator").exists());
    let before = snapshot(root);
    assert_eq!(export(0), report);
    assert_eq!(snapshot(root), before);
    let adapter = root.join("bundle/adapters/provider-send.sh");
    fs::write(&adapter, SECRET).unwrap();
    assert_eq!(export(1)["reason"], "export_conflict");
    assert_eq!(fs::read_to_string(&adapter).unwrap(), SECRET);
    fs::remove_file(&adapter).unwrap();
    symlink(src.join("adapters/provider-send.sh"), &adapter).unwrap();
    export(1);
    invoke(root, &["export", ".codex/skills"], 1);
    let other = tempfile::tempdir().unwrap();
    symlink(other.path(), root.join("link")).unwrap();
    invoke(root, &["export", "link/install"], 1);
    assert!(snapshot(other.path()).is_empty());
}
