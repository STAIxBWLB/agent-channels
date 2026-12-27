#![cfg(unix)]
use super::*;
use sha2::{Digest, Sha256};
use std::os::unix::fs::{PermissionsExt, symlink};

fn invoke(root: &Path, args: &[&str], code: i32) -> Value {
    let text = check(achan(root).args(args).arg("--json").output().unwrap(), code);
    let result: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(result["ok"], code == 0);
    for field in ["message", "next", "reason"] {
        assert!(result[field].as_str().is_some_and(|v| !v.is_empty()));
    }
    result
}

#[test]
fn list_and_export_match_the_manifest_and_allowlisted_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let list = invoke(root, &["skills", "list"], 0);
    assert_eq!(list["truncated"], false);
    assert_eq!(list["version"], env!("CARGO_PKG_VERSION"));
    let manifest: Value = serde_json::from_str(&check(
        achan(root).args(["manifest", "--json"]).output().unwrap(),
        0,
    ))
    .unwrap();
    assert!(snapshot(root).is_empty());

    let export = || invoke(root, &["skills", "export", "./channel-bundle"], 0);
    assert_eq!(list["skills"], export()["skills"]);
    let out = root.join("channel-bundle");
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    let mut expected = BTreeMap::new();
    for row in include_str!("../../skills/bundle.txt").lines() {
        let (name, source) = row.split_once(' ').unwrap_or((row, row));
        let file = out.join(name);
        assert!(file.symlink_metadata().unwrap().is_file());
        assert_eq!(
            file.metadata().unwrap().permissions().mode() & 0o100 != 0,
            name.ends_with(".sh")
        );
        assert!(
            expected
                .insert(file, fs::read(sources.join(source)).unwrap())
                .is_none()
        );
    }
    let mut actual = snapshot(&out);
    actual.retain(|p, _| p.is_file());
    assert_eq!(actual, expected);
    let rows = list["skills"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(manifest["skills"].as_array().unwrap().len(), rows.len());
    for (i, skill) in rows.iter().enumerate() {
        let name = skill["name"].as_str().unwrap();
        assert_eq!(manifest["skills"][i], format!("skills/{name}"));
        let path = out.join(name);
        let main = fs::read_to_string(path.join("SKILL.md")).unwrap();
        assert!(main.lines().count() <= 120 && main.contains(&format!("name: {name}\n")));
        let mut digest = Sha256::new();
        let mut count = 0;
        for (file, bytes) in &expected {
            if let Ok(relative) = file.strip_prefix(&path) {
                digest.update(relative.to_str().unwrap());
                digest.update([0]);
                digest.update(bytes);
                digest.update([0]);
                count += 1;
                if file.extension().unwrap() == "md" {
                    let text = std::str::from_utf8(bytes).unwrap();
                    assert!(!text.contains("../") && !text.contains("](/"));
                }
            }
        }
        assert_eq!(skill["files"], count);
        assert_eq!(skill["sha256"], format!("{:x}", digest.finalize()));
    }
    let before = snapshot(root);
    export();
    assert_eq!(before, snapshot(root));
}

#[test]
fn conflicts_links_and_managed_destinations_never_overwrite_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let reject = |dir: &str| invoke(root, &["skills", "export", dir], 1);
    let conflict = root.join("export/achan-triage/SKILL.md");
    fs::create_dir_all(conflict.parent().unwrap()).unwrap();
    fs::write(&conflict, SECRET).unwrap();
    let before = snapshot(root);
    assert_eq!(reject("export")["reason"], "export_conflict");
    reject(".codex/skills");
    reject("nested/../other");
    assert_eq!(before, snapshot(root));
    let outside = tempfile::tempdir().unwrap();
    let foreign = outside.path().join("foreign");
    fs::write(&foreign, SECRET).unwrap();
    fs::remove_file(&conflict).unwrap();
    symlink(&foreign, &conflict).unwrap();
    reject("export");
    fs::remove_file(&conflict).unwrap();
    symlink(outside.path(), root.join("export/achan-triage/references")).unwrap();
    reject("export");
    symlink(outside.path(), root.join("linked")).unwrap();
    reject("linked/skills");
    assert!(!root.join("export/achan-fetch").exists());
    assert_eq!(fs::read_to_string(foreign).unwrap(), SECRET);
    assert_eq!(snapshot(outside.path()).len(), 1);
}

#[test]
fn exports_keep_the_desktop_review_and_task_candidate_contracts() {
    let tmp = tempfile::tempdir().unwrap();
    invoke(tmp.path(), &["skills", "export", "bundle"], 0);
    let refs = tmp.path().join("bundle/achan-triage/references");
    let example = |name: &str| -> Value {
        let doc = fs::read_to_string(refs.join(name)).unwrap();
        let block = doc
            .split_once("```json\n")
            .unwrap()
            .1
            .split_once("\n```")
            .unwrap()
            .0;
        serde_json::from_str(block).unwrap()
    };
    let review = example("review.md");
    assert_eq!(review["schemaVersion"], "maru_inbox_review_v1");
    let item = &review["items"][0];
    for key in [
        "itemId",
        "itemDir",
        "title",
        "channel",
        "summaryPreview",
        "note",
    ] {
        assert!(item[key].is_string(), "{key}");
    }
    assert!(item["project"].is_null() && item["destination"].is_null());
    assert_eq!(item["confidence"], "low");
    assert_eq!(item["classification"], "info");
    assert_eq!(item["requiresConfirmation"], true);
    assert_eq!(item["recommendedAction"], "skip");
    let tasks = example("tasks.md");
    assert_eq!(tasks["schemaVersion"], "maru_task_candidates_v1");
    let task = &tasks["candidates"][0];
    for key in ["title", "summary", "draftBody"] {
        assert!(task[key].is_string());
    }
    assert!(task["originRefs"][0].is_string());
    assert!(matches!(
        task["importance"].as_str(),
        Some("high" | "medium" | "low")
    ));
    assert!((0.0..=1.0).contains(&task["confidence"].as_f64().unwrap()));
}
