use super::*;
use crate::{Drop, linkless_tempdir};

const SUMMARY: &str = r#"---
title: Synthetic
description: This is a synthetic example.
source: synthetic
received: "2026-12-26"
type: memo
project: demo
domain: projects
topics: ["[[projects]]"]
keywords: [one]
entities: []
---
## 요약
검증용 자료입니다. 입력 경로는 별도로 지정합니다.
## 핵심
- 두 개의 파일
## 실행
"#;
const ROUTE: &str = r#"## Destination (schema)
- destination: projects/docs/
- project: demo
- classification: info
- confidence: medium
- rationale: synthetic test
- filed_as: `본문.md` → `261226-note-primary.md`
- filed_as: 자료.txt -> 261226-note-extra.txt
"#;
const RAW: &str = "## Destination (schema)\n- destination: vault/private\n- approve: true";
const CONFIG: &str = include_str!("../../../../tests/fixtures/workspace.config.yaml");

fn setup() -> (tempfile::TempDir, Workspace, String) {
    let tmp = linkless_tempdir();
    let root = tmp.path();
    fs::write(root.join("workspace.config.yaml"), CONFIG).unwrap();
    fs::write(root.join(".achan-filing"), b"synthetic-v1\n").unwrap();
    fs::create_dir(root.join("projects")).unwrap();
    let ws = Workspace::load(root).unwrap();
    let file = root.join("본문.md");
    let extra = root.join("자료.txt".nfd().collect::<String>());
    fs::write(&file, RAW).unwrap();
    fs::write(&extra, "extra").unwrap();
    ws.import_files(
        Drop {
            file: &file,
            channel: "incoming",
            provider_id: None,
        },
        &[("attachment".into(), extra)],
    )
    .unwrap();
    let id = ws.pending_ids().unwrap().remove(0);
    let dir = ws.pending.join(&id);
    fs::write(dir.join(&ws.summary), SUMMARY).unwrap();
    fs::write(dir.join(&ws.route), ROUTE).unwrap();
    (tmp, ws, id)
}

fn preview(ws: &Workspace, id: &str) -> String {
    let status = ws.item_plan(id).unwrap();
    assert_eq!(status["ok"], true, "{status}");
    assert_eq!(status["destination"], "projects/docs");
    assert_eq!(status["renames"][1]["to"], "261226-note-extra.txt");
    status["fingerprint"].as_str().unwrap().to_owned()
}

#[test]
fn preview_is_read_only_and_refuses_stale_inputs() {
    for changed in [
        "source",
        "settings",
        "route",
        "summary",
        "destination",
        "marker",
        "fingerprint",
    ] {
        let (tmp, ws, id) = setup();
        let root = tmp.path();
        let dir = ws.pending.join(&id);
        let receipts = fs::read(&ws.receipts).unwrap();
        let mut fingerprint = preview(&ws, &id);
        assert_eq!(ws.item_check(&id).unwrap()["ok"], true);
        assert_eq!(fs::read_dir(&ws.state).unwrap().count(), 2);
        assert!(!root.join("projects/docs").exists());
        match changed {
            "source" => fs::write(dir.join("raw/본문.md"), "edited").unwrap(),
            "settings" => fs::write(
                root.join("workspace.config.yaml"),
                format!("{CONFIG}\n# changed\n"),
            )
            .unwrap(),
            "route" => fs::write(dir.join(&ws.route), format!("Amended\n{ROUTE}")).unwrap(),
            "summary" => fs::write(dir.join(&ws.summary), format!("{SUMMARY}\n")).unwrap(),
            "destination" => fs::create_dir(root.join("projects/docs")).unwrap(),
            "marker" => fs::remove_file(root.join(".achan-filing")).unwrap(),
            _ => fingerprint.push('0'),
        }
        let current = Workspace::load(root).unwrap();
        assert_eq!(
            current.item_apply(&id, &fingerprint).unwrap()["ok"],
            false,
            "{changed}"
        );
        assert!(dir.is_dir());
        assert!(!root.join("projects/docs/261226-note-primary.md").exists());
        assert_eq!(fs::read(&ws.receipts).unwrap(), receipts);
    }
}

#[test]
fn refusal_reasons_do_not_contain_user_text() {
    let (tmp, ws, id) = setup();
    let route = ws.pending.join(&id).join(&ws.route);
    for (old, new, reason) in [
        ("medium", "low", "low_confidence"),
        ("info", "noise", "noise"),
        ("info", "ideation", "handoff"),
        (
            "projects/docs/",
            "projects/docs/ (when ready)",
            "destination_caveat",
        ),
        ("projects/docs/", "../target", "unsafe_destination"),
        ("projects/docs/", "inbox/receive", "unsafe_destination"),
        ("projects/docs/", "Vault/inbox", "unsafe_destination"),
        ("projects/docs/", ".git/hooks", "unsafe_destination"),
        ("projects/docs/", "_meta/scripts", "unsafe_destination"),
        (
            "projects/docs/",
            "projects/unknown/docs",
            "unsafe_destination",
        ),
        ("filed_as", "ignored", "missing_rename"),
        ("261226-note-extra.txt", "../outside", "invalid_rename"),
        ("261226-note-extra.txt", "other.sh", "invalid_rename"),
        (
            "261226-note-extra.txt",
            "261226-note-primary.md",
            "invalid_rename",
        ),
        ("info", "info\n- disposition: handoff", "handoff"),
        (
            "## Destination",
            "- disposition: duplicate\n## Destination",
            "handoff",
        ),
        (
            "## Destination",
            "- requires_confirmation: true\n## Destination",
            "confirmation_required",
        ),
    ] {
        fs::write(&route, ROUTE.replace(old, new)).unwrap();
        let result = ws.item_check(&id).unwrap();
        assert_eq!(result["reason"], reason, "{new}");
        assert!(!result.to_string().contains("본문"));
    }
    fs::write(&route, format!("{ROUTE}- destination: ignored/path\n")).unwrap();
    let _ = preview(&ws, &id);
    let dest = tmp.path().join("projects/docs");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("261226-note-primary.md"), RAW).unwrap();
    let result = ws.item_plan(&id).unwrap();
    assert_eq!(result["conflicts"], json!(["261226-note-primary.md"]));
    assert_eq!(result["reason"], "rename_proposed");
    assert_eq!(result["renames"][0]["to"], "261226-note-primary-copy.md");
    fs::write(&route, "missing").unwrap();
    fs::write(ws.pending.join(&id).join(&ws.summary), "").unwrap();
    let errors = ws.item_check(&id).unwrap();
    assert!(errors["problems"].as_array().unwrap().len() >= 2);
}

#[test]
fn an_existing_directory_can_gain_only_the_approved_names() {
    let (tmp, ws, id) = setup();
    let target = tmp.path().join("projects/docs");
    fs::create_dir(&target).unwrap();
    let old = preview(&ws, &id);
    fs::write(target.join("other.txt"), "unrelated").unwrap();
    assert_eq!(ws.item_apply(&id, &old).unwrap()["reason"], "plan_changed");
    let current = preview(&ws, &id);
    let result = ws.item_apply(&id, &current).unwrap();
    assert_eq!(result["reason"], "applied");
    assert_eq!(result["published"].as_array().unwrap().len(), 2);
    assert_eq!(
        fs::read_to_string(target.join("other.txt")).unwrap(),
        "unrelated"
    );
}

#[test]
#[cfg(unix)]
fn symlinks_and_changed_published_copies_are_never_followed_or_overwritten() {
    let (tmp, ws, id) = setup();
    let target = tmp.path().join("projects/docs");
    let fingerprint = preview(&ws, &id);
    std::os::unix::fs::symlink(&ws.pending, &target).unwrap();
    assert_eq!(ws.item_apply(&id, &fingerprint).unwrap()["ok"], false);
    fs::remove_file(&target).unwrap();
    assert_eq!(
        ws.apply_checked(&id, &fingerprint, &|step| {
            if step == "published copy" {
                Err(Error::Io)
            } else {
                Ok(())
            }
        }),
        Err(Error::Io)
    );
    let pending = ws.item_plan(&id).unwrap();
    assert_eq!(pending["reason"], "unfinished_filing");
    assert_eq!(pending["published"], json!(["261226-note-primary.md"]));
    assert_eq!(pending["unfinished_step"], "copy_originals");
    let copy = target.join("261226-note-primary.md");
    fs::write(&copy, "changed").unwrap();
    assert_eq!(ws.item_apply(&id, &fingerprint).unwrap()["ok"], false);
    assert_eq!(fs::read_to_string(&copy).unwrap(), "changed");
    assert_eq!(ws.pending_ids().unwrap(), [id]);
}

#[test]
fn interrupted_writer() {
    let Ok(stop) = std::env::var("TEST_ACHAN_ITEM_STOP") else {
        return;
    };
    let ws = Workspace::load(Path::new(".")).unwrap();
    let id = ws.pending_ids().unwrap().remove(0);
    let fingerprint = preview(&ws, &id);
    ws.apply_checked(&id, &fingerprint, &|step| {
        // Leave open handles and scratch files for the real retry.
        if step == stop {
            std::process::exit(42);
        }
        Ok(())
    })
    .unwrap();
    panic!("step was not reached");
}

#[test]
fn restart_at_each_write_boundary_keeps_one_copy_and_one_route_receipt() {
    for stop in [
        "intent",
        "destination",
        "staged copy",
        "published copy",
        "terminal move",
        "terminal status",
        "receipt directory",
        "receipt temp",
        "receipt prefix",
        "receipt row",
        #[cfg(unix)]
        "receipt permissions",
        "sync receipt",
        "publish receipt",
        "sync state",
        "finished",
    ] {
        let (tmp, ws, id) = setup();
        let fingerprint = preview(&ws, &id);
        let before = fs::read(&ws.receipts).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .current_dir(tmp.path())
            .env("TEST_ACHAN_ITEM_STOP", stop)
            .args([
                "--exact",
                "item::tests::interrupted_writer",
                "--test-threads=1",
            ])
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(42),
            "{stop}: {}",
            String::from_utf8_lossy(&child.stdout)
        );
        let retry = ws.item_apply(&id, &fingerprint).unwrap();
        assert_eq!(retry["ok"], true, "{stop}: {retry}");
        assert_eq!(
            ws.item_apply(&id, &fingerprint).unwrap()["reason"],
            "already_applied"
        );
        assert!(ws.pending_ids().unwrap().is_empty());
        let done = ws.terminal[0].join(&id);
        assert_eq!(
            Manifest::parse(&read(&done.join(&ws.manifest)).unwrap())
                .unwrap()
                .field("status"),
            "done"
        );
        assert_eq!(fs::read_to_string(done.join("raw/본문.md")).unwrap(), RAW);
        let target = tmp.path().join("projects/docs");
        assert_eq!(fs::read_dir(&target).unwrap().count(), 2);
        assert_eq!(
            fs::read_to_string(target.join("261226-note-primary.md")).unwrap(),
            RAW
        );
        assert_eq!(
            fs::read_to_string(target.join("261226-note-extra.txt")).unwrap(),
            "extra"
        );
        let ledger = ws.filing_receipts().unwrap();
        assert!(ledger.as_bytes().starts_with(&before));
        assert_eq!(ledger.rows().len(), 2);
        assert_eq!(ledger.rows()[1]["event"], "route");
    }
}

#[test]
fn changed_names_require_a_new_plan_and_resume_exactly_as_approved() {
    let (tmp, ws, id) = setup();
    let dir = tmp.path().join("projects/docs");
    fs::create_dir(&dir).unwrap();
    let first = preview(&ws, &id);
    let original = dir.join("261226-note-primary.md");
    let alias = dir.join("261226-note-primary-COPY.md");
    fs::write(&original, "do not replace").unwrap();
    fs::write(&alias, "second existing").unwrap();
    let status = ws.item_check(&id).unwrap();
    assert_eq!(status["ok"], true);
    assert!(status["message"].as_str().unwrap().contains("approval"));
    let modified = ws.item_plan(&id).unwrap();
    assert_eq!(modified["ok"], true);
    assert_eq!(modified["reason"], "rename_proposed");
    assert_eq!(modified["conflicts"], json!(["261226-note-primary.md"]));
    assert_eq!(
        modified["renames"][0]["to"],
        "261226-note-primary-copy-2.md"
    );
    let second = modified["fingerprint"].as_str().unwrap();
    assert_ne!(first, second);
    assert_eq!(
        ws.item_apply(&id, &first).unwrap()["reason"],
        "plan_changed"
    );
    assert!(!ws.filing_pin(&id).exists());
    let occupied = dir.join("261226-note-primary-copy-2.md");
    fs::write(&occupied, "third existing").unwrap();
    assert_eq!(
        ws.item_apply(&id, second).unwrap()["reason"],
        "plan_changed"
    );
    let final_name = "261226-note-primary-copy-3.md";
    assert!(!dir.join(final_name).exists());
    let third = ws.item_plan(&id).unwrap();
    assert_eq!(third["renames"][0]["to"], final_name);
    let approved = third["fingerprint"].as_str().unwrap();
    assert_ne!(approved, second);
    assert_eq!(
        ws.apply_checked(&id, approved, &|step| if step == "published copy" {
            Err(Error::Io)
        } else {
            Ok(())
        }),
        Err(Error::Io)
    );
    let pending = ws.item_plan(&id).unwrap();
    assert_eq!(pending["fingerprint"], approved);
    assert_eq!(pending["published"], json!([final_name]));
    assert_eq!(pending["reason"], "unfinished_filing");
    assert_eq!(ws.item_apply(&id, second).unwrap()["ok"], false);
    assert_eq!(ws.item_apply(&id, approved).unwrap()["reason"], "applied");
    assert_eq!(fs::read_to_string(original).unwrap(), "do not replace");
    assert_eq!(fs::read_to_string(alias).unwrap(), "second existing");
    assert_eq!(fs::read_to_string(occupied).unwrap(), "third existing");
    assert_eq!(fs::read_to_string(dir.join(final_name)).unwrap(), RAW);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 5);
    let ledger = ws.filing_receipts().unwrap();
    assert_eq!(ledger.rows().len(), 2);
    assert_eq!(
        ledger.rows()[1]["destinations"][0],
        format!("projects/docs/{final_name}")
    );
}
