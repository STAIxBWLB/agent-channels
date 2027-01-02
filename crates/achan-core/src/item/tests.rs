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

fn settings(filing: &str) -> String {
    CONFIG.replacen("inbox:\n", &format!("inbox:\n  {filing}\n"), 1)
}

// Turn a rehearsal copy into a workspace that only the switch opens.
fn unmarked(root: &Path, filing: &str) -> Workspace {
    let _ = fs::remove_file(root.join(".achan-filing"));
    fs::write(root.join("workspace.config.yaml"), settings(filing)).unwrap();
    Workspace::load(root).unwrap()
}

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

// One pending item with a single original, for rules that depend on its type.
fn setup_one(name: &str, bytes: &[u8], renames: &str) -> (tempfile::TempDir, Workspace, String) {
    let tmp = linkless_tempdir();
    let root = tmp.path();
    fs::write(root.join("workspace.config.yaml"), CONFIG).unwrap();
    fs::write(root.join(".achan-filing"), b"synthetic-v1\n").unwrap();
    fs::create_dir(root.join("projects")).unwrap();
    let ws = Workspace::load(root).unwrap();
    let file = root.join(name);
    fs::write(&file, bytes).unwrap();
    let source = Drop {
        file: &file,
        channel: "incoming",
        provider_id: None,
    };
    ws.import_files(source, &[]).unwrap();
    let id = ws.pending_ids().unwrap().remove(0);
    let dir = ws.pending.join(&id);
    fs::write(dir.join(&ws.summary), SUMMARY).unwrap();
    let route = ROUTE.split("- filed_as").next().unwrap();
    fs::write(dir.join(&ws.route), format!("{route}{renames}")).unwrap();
    (tmp, ws, id)
}

// An older intake tool kept attachments in a folder. Import cannot build that
// tree, so move two recorded files there and rewrite their manifest rows.
fn setup_nested(folder: &str, renames: &str) -> (tempfile::TempDir, Workspace, String) {
    let tmp = linkless_tempdir();
    let root = tmp.path();
    fs::write(root.join("workspace.config.yaml"), CONFIG).unwrap();
    fs::write(root.join(".achan-filing"), b"synthetic-v1\n").unwrap();
    fs::create_dir(root.join("projects")).unwrap();
    let ws = Workspace::load(root).unwrap();
    let file = root.join("message.md");
    fs::write(&file, RAW).unwrap();
    let extra = ["one.txt", "two.pdf"].map(|name| {
        fs::write(root.join(name), name).unwrap();
        ("attachment".to_owned(), root.join(name))
    });
    let source = Drop {
        file: &file,
        channel: "incoming",
        provider_id: None,
    };
    ws.import_files(source, &extra).unwrap();
    let id = ws.pending_ids().unwrap().remove(0);
    let dir = ws.pending.join(&id);
    let raw = dir.join(&ws.raw);
    fs::create_dir_all(raw.join(folder)).unwrap();
    let mut manifest = fs::read_to_string(dir.join(&ws.manifest)).unwrap();
    for name in ["one.txt", "two.pdf"] {
        fs::rename(raw.join(name), raw.join(folder).join(name)).unwrap();
        let row = format!("raw/{name}");
        assert_eq!(manifest.matches(&row).count(), 1);
        manifest = manifest.replace(&row, &format!("raw/{folder}/{name}"));
    }
    fs::write(dir.join(&ws.manifest), manifest).unwrap();
    fs::write(dir.join(&ws.summary), SUMMARY).unwrap();
    let route = ROUTE.split("- filed_as").next().unwrap();
    fs::write(dir.join(&ws.route), format!("{route}{renames}")).unwrap();
    (tmp, ws, id)
}

// Every path below a directory, folders included, with the file contents.
fn tree(dir: &Path) -> Vec<(String, Option<String>)> {
    let mut rows = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if path.is_dir() {
            rows.push((name.clone(), None));
            for (inner, text) in tree(&path) {
                rows.push((format!("{name}/{inner}"), text));
            }
        } else if name == "achan.lock" {
            // Always empty. Windows refuses to read it while a filing holds it.
            rows.push((name, Some(String::new())));
        } else {
            rows.push((name, Some(fs::read_to_string(&path).unwrap())));
        }
    }
    rows.sort();
    rows
}

fn nested_tree(folder: &str) -> Vec<(String, Option<String>)> {
    let mut rows = vec![
        (folder.to_owned(), None),
        (format!("{folder}/one.txt"), Some("one.txt".into())),
        (format!("{folder}/two.pdf"), Some("two.pdf".into())),
        ("message.md".to_owned(), Some(RAW.into())),
    ];
    rows.sort();
    rows
}

fn refused_only_for(result: &Value, reason: &str) {
    assert_eq!(result["ok"], false, "{result}");
    assert_eq!(result["reason"], reason, "{result}");
    assert_eq!(result["problems"], json!([reason]), "{result}");
}

fn fingerprint(ws: &Workspace, id: &str) -> String {
    let status = ws.item_plan(id).unwrap();
    assert_eq!(status["ok"], true, "{status}");
    status["fingerprint"].as_str().unwrap().to_owned()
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
fn a_refused_summary_names_every_failed_rule_and_no_value() {
    let (_tmp, ws, id) = setup();
    let dir = ws.pending.join(&id);
    let summary = dir.join(&ws.summary);
    let long = format!("description: {}", "PRIVATE".repeat(29));
    for (old, new, names) in [
        ("---\ntitle", "title", &["frontmatter"][..]),
        ("keywords: [one]", "keywords: [PRIVATE", &["frontmatter"]),
        ("title: Synthetic", "title: [PRIVATE]", &["title"]),
        ("source: synthetic", "source: ' '", &["source"]),
        ("project: demo", "project: [PRIVATE]", &["project"]),
        (
            "description: This is a synthetic example.",
            &long,
            &["description"],
        ),
        (
            "title: Synthetic",
            "title: This is a synthetic example.",
            &["description"],
        ),
        ("2026-12-26", "2026-12-26 PRIVATE", &["received"]),
        ("2026-12-26", "2026-2-6", &["received"]),
        ("type: memo", "type: PRIVATE", &["type"]),
        ("domain: projects", "domain: PRIVATE", &["domain"]),
        ("\"[[projects]]\"", "PRIVATE", &["topics"]),
        ("[\"[[projects]]\"]", "[]", &["topics"]),
        ("keywords: [one]", "keywords: PRIVATE", &["keywords"]),
        ("entities: []", "entities: PRIVATE", &["entities"]),
        ("## 실행", "## PRIVATE", &["sections"]),
        (
            "domain: projects\ntopics: [\"[[projects]]\"]",
            "domain: PRIVATE\ntopics: [PRIVATE]",
            &["domain", "topics"],
        ),
    ] {
        assert!(SUMMARY.contains(old), "{old}");
        fs::write(&summary, SUMMARY.replacen(old, new, 1)).unwrap();
        for result in [ws.item_check(&id).unwrap(), ws.item_plan(&id).unwrap()] {
            assert_eq!(result["reason"], "invalid_summary", "{new}");
            assert_eq!(result["problems"], json!(["invalid_summary"]), "{new}");
            assert_eq!(result["summary_problems"], json!(names), "{new}");
            assert!(!result.to_string().contains("PRIVATE"), "{new}");
        }
    }
    // Each part is judged on its own bytes.
    let block = SUMMARY.split_once("## ").unwrap().0;
    let fence = block.trim_end();
    let wrong = fence.replace("type: memo", "type: PRIVATE");
    for (bytes, names) in [
        (fence.as_bytes().to_vec(), &["sections"][..]),
        (fence.replace('\n', "\r\n").into_bytes(), &["sections"]),
        (wrong.clone().into_bytes(), &["sections", "type"]),
        ([SUMMARY.as_bytes(), b"\xff"].concat(), &["sections"]),
        (
            [wrong.as_bytes(), b"\n## \xff"].concat(),
            &["sections", "type"],
        ),
        ([fence.as_bytes(), b"\xff"].concat(), &["frontmatter"]),
        (b"---\ntitle: \xff\n---\n".to_vec(), &["frontmatter"]),
        (b"---\n- title: PRIVATE\n---\n".to_vec(), &["frontmatter"]),
        (b"---\n---\ntitle: PRIVATE\n---".to_vec(), &["frontmatter"]),
    ] {
        fs::write(&summary, &bytes).unwrap();
        let result = ws.item_check(&id).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert_eq!(result["summary_problems"], json!(names), "{text}");
        assert!(!result.to_string().contains("PRIVATE"));
    }
    // The names stay when another problem comes first or the summary is absent.
    fs::write(&summary, SUMMARY.replace("type: memo", "type: PRIVATE")).unwrap();
    fs::write(dir.join(&ws.manifest), "broken").unwrap();
    let result = ws.item_check(&id).unwrap();
    assert_eq!(result["reason"], "invalid_manifest");
    assert_eq!(result["summary_problems"], json!(["type"]));
    fs::remove_file(&summary).unwrap();
    let result = ws.item_check(&id).unwrap();
    assert_eq!(result["summary_problems"], json!(["frontmatter"]));
}

#[test]
fn a_valid_summary_has_no_summary_problems() {
    let (_tmp, ws, id) = setup();
    assert!(
        ws.item_check(&id)
            .unwrap()
            .get("summary_problems")
            .is_none()
    );
    let route = ws.pending.join(&id).join(&ws.route);
    fs::write(&route, ROUTE.replace("medium", "low")).unwrap();
    let result = ws.item_check(&id).unwrap();
    assert_eq!(result["reason"], "low_confidence");
    assert!(result.get("summary_problems").is_none());
}

// The fingerprint is a hash of these bytes. A filing that an older release
// left unfinished can resume only while a flat item still gives the same ones.
#[test]
fn a_flat_item_keeps_the_commitment_of_release_0_1_6() {
    let (tmp, ws, id) = setup();
    let plan = ws
        .inspect_item(&id, &ws.filing_receipts().unwrap(), None)
        .unwrap_or_else(|status| panic!("{status}"));
    // These parts differ on every run. Everything else is a fixed literal.
    let config = &ws.config_digest;
    let parent = directory(&tmp.path().join("projects")).unwrap();
    let done = digest(&plan.done);
    let manifest = digest(plan.item.as_bytes());
    let extra = &plan.files[1].from;
    assert_eq!(extra.nfc().collect::<String>(), "자료.txt");
    let expected = [
        format!(r#"{{"config":"{config}","conflicts":[],"destination":"projects/docs","#),
        r#""directory":{"entries":"4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945","#.into(),
        format!(r#""leaf":null,"parent":{parent}}},"done":"{done}","files":["#),
        r#"{"from":"본문.md","sha256":"6ae8109e0d127150ed5c3a90213b1f9ca46554654871caa78ee857602184f388","#.into(),
        format!(r#""to":"261226-note-primary.md"}},{{"from":"{extra}","#),
        r#""sha256":"c8dee78f8c7b466c881847accc196998bad00e2b96c5ef913dfbe454d3807c96","#.into(),
        format!(r#""to":"261226-note-extra.txt"}}],"manifest":"{manifest}","#),
        r#""route":"52e9ef8cf217bfd3af05ddb2bfb86d2d2f73acdd33c391cb4d44cc00f5faa7d5","#.into(),
        format!(r#""schema":"achan-filing/v1","source":"inbox/items/pending/{id}","#),
        r#""summary":"b6b36c7ee9ab8728157dd26151f8ea883a40433193c27696b6734837a1d7007f"}"#.into(),
    ]
    .concat();
    assert_eq!(plan.commitment.to_string(), expected);
    assert_eq!(preview(&ws, &id), digest(expected));
}

#[test]
fn any_type_can_be_renamed_with_the_same_extension() {
    for (name, to, bytes) in [
        ("대화 기록.jsonl", "261226-chat.jsonl", &b"{\"a\":1}\n"[..]),
        (
            "서식.PDF",
            "261226-form.pdf",
            &b"%PDF-1.7\n\x00\xff\xfe"[..],
        ),
        ("notes.hwpx", "261226-notes.hwpx", &b"PK\x03\x04"[..]),
        ("LICENSE", "261226-license", &b"text"[..]),
    ] {
        let (tmp, ws, id) = setup_one(name, bytes, &format!("- filed_as: `{name}` -> `{to}`\n"));
        assert_eq!(ws.item_check(&id).unwrap()["ok"], true, "{name}");
        let plan = ws.item_plan(&id).unwrap();
        assert_eq!(plan["reason"], "planned", "{name}");
        assert_eq!(plan["renames"][0]["to"], to);
        let fingerprint = plan["fingerprint"].as_str().unwrap();
        let result = ws.item_apply(&id, fingerprint).unwrap();
        assert_eq!(result["reason"], "applied", "{name}: {result}");
        let target = tmp.path().join("projects/docs");
        assert_eq!(fs::read(target.join(to)).unwrap(), bytes);
        assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
    }
}

#[test]
fn only_tracked_text_must_be_renamed() {
    for name in ["대화.jsonl", "서식.pdf", "본문"] {
        let (_tmp, ws, id) = setup_one(name, b"data", "");
        let plan = ws.item_plan(&id).unwrap();
        assert_eq!(plan["reason"], "planned", "{name}");
        assert_eq!(plan["renames"], json!([{"from":name,"to":name}]));
    }
    for name in ["본문.md", "자료.TXT", "그림.svg"] {
        let (_tmp, ws, id) = setup_one(name, b"data", "");
        let result = ws.item_check(&id).unwrap();
        assert_eq!(result["problems"], json!(["missing_rename"]), "{name}");
    }
}

#[test]
fn a_rename_of_any_type_is_still_one_safe_ascii_name() {
    for name in ["대화.jsonl", "서식.pdf"] {
        let ext = name.rsplit_once('.').unwrap().1;
        for to in [
            "chat.txt".to_owned(),
            "chat".to_owned(),
            format!("chat log.{ext}"),
            format!("기록.{ext}"),
            format!("sub/chat.{ext}"),
            format!("../chat.{ext}"),
            format!(".chat.{ext}"),
        ] {
            let (_tmp, ws, id) = setup_one(name, b"data", &format!("- filed_as: {name} -> {to}\n"));
            let result = ws.item_check(&id).unwrap();
            assert_eq!(result["reason"], "invalid_rename", "{name} -> {to}");
        }
        let twice = format!("- filed_as: {name} -> a.{ext}\n- filed_as: {name} -> b.{ext}\n");
        let (_tmp, ws, id) = setup_one(name, b"data", &twice);
        let result = ws.item_check(&id).unwrap();
        assert_eq!(result["reason"], "invalid_rename", "{name} twice");
    }
    let (_tmp, ws, id) = setup_one("본문", b"data", "- filed_as: 본문 -> body.txt\n");
    let result = ws.item_check(&id).unwrap();
    assert_eq!(result["reason"], "invalid_rename", "added extension");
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
    let fingerprint = fingerprint(&ws, &id);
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

// Run a real process that exits at one step and leaves its scratch files.
fn stop_at(root: &Path, stop: &str) {
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(root)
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
}

#[test]
fn restart_at_each_write_boundary_keeps_one_copy_and_one_route_receipt() {
    let steps = [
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
    ];
    for (stop, live) in steps
        .iter()
        .flat_map(|stop| [(*stop, false), (*stop, true)])
    {
        let (tmp, mut ws, id) = setup();
        if live {
            ws = unmarked(tmp.path(), "filing: live");
        }
        let fingerprint = preview(&ws, &id);
        let before = fs::read(&ws.receipts).unwrap();
        stop_at(tmp.path(), stop);
        let scratch = ws.filing_scratch(&id);
        assert!(stop != "staged copy" || tree(&scratch).len() == 1);
        let retry = ws.item_apply(&id, &fingerprint).unwrap();
        assert_eq!(retry["ok"], true, "{stop}: {retry}");
        assert!(!scratch.exists(), "{stop}");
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

#[test]
fn a_nested_item_is_planned_and_filed_as_the_same_tree() {
    let (tmp, ws, id) = setup_nested("attachments", "");
    assert_eq!(ws.item_check(&id).unwrap()["reason"], "valid");
    let plan = ws.item_plan(&id).unwrap();
    let names = ["message.md", "attachments/one.txt", "attachments/two.pdf"];
    assert_eq!(
        plan["renames"],
        json!(names.map(|name| json!({"from":name,"to":name})))
    );
    assert_eq!(plan["conflicts"], json!([]));
    let approved = plan["fingerprint"].as_str().unwrap();
    let result = ws.item_apply(&id, approved).unwrap();
    assert_eq!(result["reason"], "applied", "{result}");
    assert_eq!(result["published"], json!(names));
    assert_eq!(
        tree(&tmp.path().join("projects/docs")),
        nested_tree("attachments")
    );
    assert!(ws.pending_ids().unwrap().is_empty());
    let done = ws.terminal[0].join(&id).join(&ws.raw);
    assert_eq!(tree(&done), nested_tree("attachments"));
    let ledger = ws.filing_receipts().unwrap();
    assert_eq!(ledger.rows().len(), 2);
    assert_eq!(
        ledger.rows()[1]["destinations"],
        json!(names.map(|name| format!("projects/docs/{name}")))
    );
    assert_eq!(
        ws.item_apply(&id, approved).unwrap()["reason"],
        "already_applied"
    );
}

#[test]
fn an_occupied_folder_name_needs_a_new_approval() {
    let (tmp, ws, id) = setup_nested("attachments", "");
    let target = tmp.path().join("projects/docs");
    fs::create_dir(&target).unwrap();
    let old = fingerprint(&ws, &id);
    // A folder on a file system that ignores case has the same name.
    let theirs = target.join("Attachments");
    fs::create_dir(&theirs).unwrap();
    fs::write(theirs.join("one.txt"), "unrelated").unwrap();
    let plan = ws.item_plan(&id).unwrap();
    assert_eq!(plan["reason"], "rename_proposed");
    assert_eq!(plan["conflicts"], json!(["attachments"]));
    assert_eq!(plan["renames"][1]["to"], "attachments-copy/one.txt");
    assert_eq!(plan["renames"][2]["to"], "attachments-copy/two.pdf");
    let new = plan["fingerprint"].as_str().unwrap();
    assert_ne!(old, new);
    assert_eq!(ws.item_apply(&id, &old).unwrap()["reason"], "plan_changed");
    assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
    assert_eq!(ws.item_apply(&id, new).unwrap()["reason"], "applied");
    assert_eq!(
        tree(&theirs),
        [("one.txt".to_owned(), Some("unrelated".into()))]
    );
    fs::remove_dir_all(&theirs).unwrap();
    assert_eq!(tree(&target), nested_tree("attachments-copy"));
}

#[test]
fn a_nested_restart_keeps_one_folder_one_move_and_one_receipt() {
    for stop in [
        "intent",
        "destination",
        "folder copy",
        "staged folder",
        "published folder",
        "staged copy",
        "published copy",
        "terminal move",
        "terminal status",
        "receipt row",
        "publish receipt",
        "finished",
    ] {
        let (tmp, ws, id) = setup_nested("attachments", "");
        let approved = fingerprint(&ws, &id);
        let other = ws.state.join(".tmpOTHER0");
        fs::create_dir(&other).unwrap();
        stop_at(tmp.path(), stop);
        let scratch = ws.filing_scratch(&id);
        let left = ["folder copy", "staged folder", "staged copy"].contains(&stop);
        assert!(!left || !tree(&scratch).is_empty(), "{stop}");
        let target = tmp.path().join("projects/docs");
        // The folder is absent or complete. A reader never sees half of it.
        let folder = target.join("attachments");
        assert!(!folder.exists() || tree(&folder).len() == 2, "{stop}");
        let retry = ws.item_apply(&id, &approved).unwrap();
        assert_eq!(retry["ok"], true, "{stop}: {retry}");
        assert_eq!(tree(&target), nested_tree("attachments"), "{stop}");
        assert!(ws.pending_ids().unwrap().is_empty());
        assert_eq!(fs::read_dir(&ws.terminal[0]).unwrap().count(), 1);
        assert_eq!(ws.filing_receipts().unwrap().rows().len(), 2, "{stop}");
        // Only the folder of this filing goes away.
        assert!(!scratch.exists() && other.exists(), "{stop}");
    }
}

#[test]
fn a_scratch_folder_of_someone_else_is_kept_and_stops_the_first_write() {
    let (tmp, mut ws, id) = setup_nested("attachments", "");
    let approved = fingerprint(&ws, &id);
    let scratch = ws.filing_scratch(&id);
    let refused = |ws: &Workspace, kept: &Path, error: Error| {
        assert_eq!(ws.item_apply(&id, &approved), Err(error));
        assert_eq!(tree(kept), [("kept.txt".into(), Some("kept".into()))]);
        assert!(!ws.filing_pin(&id).exists());
        assert!(!tmp.path().join("projects/docs").exists());
        assert!(ws.pending_ids().unwrap().contains(&id));
    };
    fs::create_dir(&scratch).unwrap();
    fs::write(scratch.join("kept.txt"), "kept").unwrap();
    refused(&ws, &scratch, Error::Conflict);
    // So is a configured path in there, whether or not it exists yet.
    let cursors = std::mem::replace(&mut ws.cursors, scratch.join("runs.jsonl"));
    refused(&ws, &scratch, Error::Config);
    ws.cursors = cursors;
    #[cfg(unix)]
    {
        let away = tmp.path().join("away");
        fs::rename(&scratch, &away).unwrap();
        std::os::unix::fs::symlink(&away, &scratch).unwrap();
        refused(&ws, &away, Error::Config);
    }
}

#[test]
fn a_changed_published_folder_stops_the_retry_and_stays_as_it_is() {
    let changes = ["edited", "added", "removed", "folder", "gone", "finder"];
    // A receipt that is already written does not end the check.
    for (stop, change) in ["published folder", "publish receipt"]
        .iter()
        .flat_map(|stop| changes.map(|change| (*stop, change)))
    {
        // Before the receipt, a folder that is gone is simply published again.
        if (stop, change) == ("published folder", "gone") {
            continue;
        }
        let (tmp, ws, id) = setup_nested("attachments", "");
        let approved = fingerprint(&ws, &id);
        stop_at(tmp.path(), stop);
        let pending = ws.pending_ids().unwrap();
        let receipts = fs::read(&ws.receipts).unwrap();
        let target = tmp.path().join("projects/docs");
        let folder = target.join("attachments");
        match change {
            "edited" => fs::write(folder.join("one.txt"), "edited").unwrap(),
            "added" => fs::write(folder.join("new.txt"), "added").unwrap(),
            "removed" => fs::remove_file(folder.join("one.txt")).unwrap(),
            "folder" => fs::create_dir(folder.join("empty")).unwrap(),
            "gone" => fs::remove_dir_all(&folder).unwrap(),
            _ => fs::write(folder.join(".DS_Store"), "finder").unwrap(),
        }
        let before = tree(&target);
        // The preview and the retry must give the same answer.
        let shown = ws.item_plan(&id).unwrap();
        assert_eq!(shown["ok"], false);
        assert_eq!(
            shown["reason"],
            if change == "finder" {
                "unfinished_filing"
            } else {
                "unfinished_filing_changed"
            },
            "{stop}: {change}: {shown}"
        );
        let result = ws.item_apply(&id, &approved).unwrap();
        // Finder writes its own file when a person looks. That is no edit.
        if change == "finder" {
            assert_eq!(result["ok"], true, "{result}");
            continue;
        }
        assert_eq!(
            result["reason"], "unfinished_filing_changed",
            "{stop}: {change}"
        );
        assert_eq!(tree(&target), before, "{stop}: {change}");
        assert_eq!(ws.pending_ids().unwrap(), pending);
        assert_eq!(fs::read(&ws.receipts).unwrap(), receipts);
        assert!(ws.filing_pin(&id).exists(), "{stop}: {change}");
    }
}

#[test]
fn another_file_at_the_destination_does_not_hold_a_recorded_filing() {
    let (tmp, ws, id) = setup_nested("attachments", "");
    let target = tmp.path().join("projects/docs");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("attachments"), "theirs").unwrap();
    let approved = fingerprint(&ws, &id);
    stop_at(tmp.path(), "publish receipt");
    fs::write(target.join("other.txt"), "other").unwrap();
    // The requested name is free again. The approved one stays.
    fs::remove_file(target.join("attachments")).unwrap();
    let shown = ws.item_plan(&id).unwrap();
    assert_eq!(shown["reason"], "unfinished_filing", "{shown}");
    assert_eq!(shown["unfinished_step"], "settle_item");
    assert_eq!(shown["fingerprint"], approved);
    let names = |list: &Value| list.as_array().unwrap().len();
    assert_eq!(names(&shown["published"]), names(&shown["renames"]));
    let result = ws.item_apply(&id, &approved).unwrap();
    assert_eq!(result["reason"], "already_applied", "{result}");
    assert!(!ws.filing_pin(&id).exists());
}

#[test]
fn a_folder_lost_after_the_move_is_a_change_in_the_preview_too() {
    for existing in [false, true] {
        folder_lost_after_the_move(existing);
    }
}

fn folder_lost_after_the_move(existing: bool) {
    let (tmp, ws, id) = setup_nested("attachments", "");
    if existing {
        fs::create_dir_all(tmp.path().join("projects/docs")).unwrap();
    }
    let approved = fingerprint(&ws, &id);
    stop_at(tmp.path(), "terminal move");
    let folder = tmp.path().join("projects/docs/attachments");
    fs::remove_dir_all(&folder).unwrap();
    let shown = ws.item_plan(&id).unwrap();
    assert_eq!(shown["reason"], "unfinished_filing_changed", "{shown}");
    let refused = || {
        let result = ws.item_apply(&id, &approved).unwrap();
        assert_eq!(result["ok"], false);
        assert_eq!(result["problems"], json!(["unfinished_filing_changed"]));
        assert!(ws.filing_pin(&id).exists());
    };
    refused();
    assert!(!folder.exists());
    // The retry does not create a lost destination again.
    let target = tmp.path().join("projects/docs");
    fs::remove_dir_all(&target).unwrap();
    refused();
    assert!(!target.exists());
}

#[cfg(unix)]
#[test]
fn a_recorded_item_behind_a_link_is_refused_by_preview_and_retry() {
    let (tmp, ws, id) = setup_nested("attachments", "");
    let approved = fingerprint(&ws, &id);
    stop_at(tmp.path(), "publish receipt");
    let (done, away) = (ws.terminal[0].join(&id), tmp.path().join("away"));
    fs::rename(&done, &away).unwrap();
    std::os::unix::fs::symlink(&away, &done).unwrap();
    for result in [ws.item_plan(&id), ws.item_apply(&id, &approved)] {
        refused_only_for(&result.unwrap(), "unsafe_item");
    }
    assert!(ws.filing_pin(&id).exists());
}

// Only a file system that keeps both Unicode forms apart can show this.
#[cfg(target_os = "linux")]
#[test]
fn a_copy_in_the_other_unicode_form_is_not_published_twice() {
    let (tmp, ws, id) = setup_one("자료.pdf", b"one", "");
    let approved = fingerprint(&ws, &id);
    stop_at(tmp.path(), "published copy");
    let target = tmp.path().join("projects/docs");
    let other = target.join("자료.pdf".nfd().collect::<String>());
    fs::rename(target.join("자료.pdf"), &other).unwrap();
    let result = ws.item_apply(&id, &approved).unwrap();
    assert_eq!(result["reason"], "unfinished_filing_changed", "{result}");
    assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
}

#[test]
fn a_name_that_the_file_system_cannot_hold_is_refused_before_any_write() {
    for exists in [false, true] {
        for (bytes, reason) in [(256, "unsafe_destination"), (255, "valid")] {
            let long = format!("{}.txt", "a".repeat(bytes - 4));
            let row = format!("- filed_as: attachments/one.txt -> {long}\n");
            let (tmp, ws, id) = setup_nested("attachments", &row);
            if exists {
                fs::create_dir(tmp.path().join("projects/docs")).unwrap();
            }
            assert_eq!(ws.item_check(&id).unwrap()["reason"], reason, "{bytes}");
        }
    }
}

#[test]
fn unsafe_nested_originals_are_refused_before_any_write() {
    let refuse = |ws: &Workspace, id: &str, approved: &str, reason: &str, case: &str| {
        let receipts = fs::read(&ws.receipts).unwrap();
        let result = ws.item_plan(id).unwrap();
        assert_eq!(result["ok"], false, "{case}");
        assert_eq!(result["problems"], json!([reason]), "{case}");
        // An approval from before the change does not open the item either.
        let applied = ws.item_apply(id, approved);
        assert!(!applied.is_ok_and(|result| result["ok"] == true), "{case}");
        assert_eq!(fs::read(&ws.receipts).unwrap(), receipts, "{case}");
        assert!(!ws.base.join("projects/docs").exists());
        assert!(!ws.filing_pin(id).exists());
        assert_eq!(ws.pending_ids().unwrap(), [id]);
    };
    let (_tmp, ws, id) = setup_nested("attachments/second", "");
    refuse(&ws, &id, &"0".repeat(64), "nested_too_deep", "second level");
    for case in [
        "unrecorded",
        "empty folder",
        "inner folder",
        "recorded link",
        "linked folder",
        "special file",
    ] {
        #[cfg(not(unix))]
        if ["recorded link", "linked folder", "special file"].contains(&case) {
            continue;
        }
        let (tmp, ws, id) = setup_nested("attachments", "");
        let raw = ws.pending.join(&id).join(&ws.raw);
        let folder = raw.join("attachments");
        let approved = fingerprint(&ws, &id);
        match case {
            "unrecorded" => fs::write(folder.join("new.txt"), "new").unwrap(),
            "empty folder" => fs::create_dir(raw.join("empty")).unwrap(),
            "inner folder" => fs::create_dir(folder.join("empty")).unwrap(),
            #[cfg(unix)]
            "recorded link" => {
                let outside = tmp.path().join("one.txt");
                fs::remove_file(folder.join("one.txt")).unwrap();
                std::os::unix::fs::symlink(outside, folder.join("one.txt")).unwrap();
            }
            #[cfg(unix)]
            "linked folder" => {
                let outside = tmp.path().join("outside");
                fs::rename(&folder, &outside).unwrap();
                std::os::unix::fs::symlink(outside, &folder).unwrap();
            }
            #[cfg(unix)]
            "special file" => {
                let fifo = std::process::Command::new("mkfifo")
                    .arg(folder.join("pipe"))
                    .status();
                assert!(fifo.unwrap().success());
            }
            _ => unreachable!(),
        }
        refuse(&ws, &id, &approved, "original_changed", case);
        drop(tmp);
    }
    for path in [
        "raw/../one.txt",
        "raw/attachments/..",
        "raw/attachments//one.txt",
        "raw/./one.txt",
        "raw//one.txt",
        "raw/attachments/.hidden.txt",
    ] {
        let (_tmp, ws, id) = setup_nested("attachments", "");
        let approved = fingerprint(&ws, &id);
        let manifest = ws.pending.join(&id).join(&ws.manifest);
        let text = fs::read_to_string(&manifest).unwrap();
        fs::write(&manifest, text.replace("raw/attachments/one.txt", path)).unwrap();
        refuse(&ws, &id, &approved, "invalid_files", path);
    }
}

// A directory path that leaves room for `room` more bytes and the end mark.
#[cfg(unix)]
fn deep(root: &Path, room: usize) -> PathBuf {
    let limit = if cfg!(target_os = "linux") {
        4096
    } else {
        1024
    };
    let mut path = root.to_path_buf();
    loop {
        let left = limit - 1 - room - path.as_os_str().len();
        if left <= 200 {
            return path.join("d".repeat(left - 1));
        }
        path.push("d".repeat(100));
    }
}

#[cfg(unix)]
#[test]
fn a_journal_path_that_is_too_long_is_an_unsafe_destination() {
    let (tmp, mut ws, id) = setup();
    let approved = fingerprint(&ws, &id);
    let journal = ws.filing_pin(&id);
    let name = journal.file_name().unwrap().len() + 1;
    ws.state = deep(tmp.path(), name);
    assert_eq!(ws.item_plan(&id).unwrap()["reason"], "planned");
    // The second path has no room for the lock file either.
    for room in [name - 1, 1] {
        ws.state = deep(tmp.path(), room);
        for result in [ws.item_plan(&id), ws.item_apply(&id, &approved)] {
            refused_only_for(&result.unwrap(), "unsafe_destination");
        }
        assert!(!ws.state.exists());
    }
}

#[cfg(unix)]
#[test]
fn a_later_path_that_is_too_long_is_refused_before_any_write() {
    let long = format!("{}.txt", "a".repeat(247));
    let row = format!("- filed_as: attachments/one.txt -> {long}\n");
    let (tmp, mut ws, id) = setup_nested("attachments", &row);
    assert_eq!(ws.item_check(&id).unwrap()["reason"], "valid");
    let build = "/.tmpXXXXXX/files/".len() + long.len();
    let kept = format!("/{id}/{}/attachments/one.txt", ws.raw).len();
    let (state, done) = (ws.state.clone(), ws.terminal[0].clone());
    for (missing, expected) in [(0, "valid"), (1, "unsafe_destination")] {
        ws.state = deep(tmp.path(), build - missing);
        assert_eq!(ws.item_check(&id).unwrap()["reason"], expected, "state");
        assert!(!ws.state.exists());
        ws.state = state.clone();
        ws.terminal[0] = deep(tmp.path(), kept - missing);
        assert_eq!(ws.item_check(&id).unwrap()["reason"], expected, "done");
        ws.terminal[0] = done.clone();
    }
    // A name below a missing directory is checked as well.
    for (length, expected) in [(255, "valid"), (256, "unsafe_destination")] {
        ws.terminal[0] = tmp.path().join("archive").join("d".repeat(length));
        assert_eq!(ws.item_check(&id).unwrap()["reason"], expected, "name");
        assert!(!tmp.path().join("archive").exists());
    }
    ws.terminal[0] = done.clone();
    // The receipt log is written through a temporary file next to it.
    let receipts = ws.receipts.clone();
    for (missing, expected) in [(0, "valid"), (1, "unsafe_destination")] {
        let parent = deep(tmp.path(), "/.tmpXXXXXX".len() - missing);
        fs::create_dir_all(&parent).unwrap();
        ws.receipts = parent.join("log.jsonl");
        fs::copy(&receipts, &ws.receipts).unwrap();
        assert_eq!(ws.item_check(&id).unwrap()["reason"], expected, "receipt");
    }
    ws.receipts = receipts;
    // The longest path can also belong to a file next to the folder.
    let dir = ws.pending.join(&id);
    let raw = dir.join(&ws.raw);
    let manifest = fs::read_to_string(dir.join(&ws.manifest)).unwrap();
    let name = fs::read_dir(&raw)
        .unwrap()
        .map(|entry| entry.unwrap())
        .find(|entry| entry.path().is_file())
        .unwrap()
        .file_name()
        .into_string()
        .unwrap();
    let long = format!("{}.md", "b".repeat(200));
    fs::rename(raw.join(&name), raw.join(&long)).unwrap();
    assert_eq!(manifest.matches(&format!("raw/{name}")).count(), 1);
    let text = manifest.replace(&format!("raw/{name}"), &format!("raw/{long}"));
    fs::write(dir.join(&ws.manifest), text).unwrap();
    let kept = format!("/{id}/{}/{long}", ws.raw).len();
    for (missing, expected) in [(0, "valid"), (1, "unsafe_destination")] {
        ws.terminal[0] = deep(tmp.path(), kept - missing);
        assert_eq!(ws.item_check(&id).unwrap()["reason"], expected, "beside");
    }
}

// Only a file system that keeps both Unicode forms apart can hold these.
#[cfg(target_os = "linux")]
#[test]
fn originals_that_differ_only_in_unicode_form_are_refused_next_to_a_folder() {
    let split = "첨부".nfd().collect::<String>();
    let layouts = [
        // A file next to the folder of the same name, then two files in it.
        ["첨부/one.txt".to_owned(), split.clone()],
        ["첨부/첨부".to_owned(), format!("첨부/{split}")],
        // The row reaches one of these. The other still has no ASCII name.
        ["첨부/첨부.txt".to_owned(), format!("첨부/{split}.txt")],
    ];
    let row = "- filed_as: 첨부 -> files\n- filed_as: 첨부/첨부.txt -> one.txt\n";
    for layout in layouts {
        let (_tmp, ws, id) = setup_nested("첨부", row);
        let dir = ws.pending.join(&id);
        let mut manifest = fs::read_to_string(dir.join(&ws.manifest)).unwrap();
        for (old, new) in ["첨부/one.txt", "첨부/two.pdf"].iter().zip(&layout) {
            let raw = dir.join(&ws.raw);
            fs::rename(raw.join(old), raw.join(new)).unwrap();
            manifest = manifest.replace(&format!("raw/{old}"), &format!("raw/{new}"));
        }
        fs::write(dir.join(&ws.manifest), manifest).unwrap();
        let shown = ws.item_plan(&id).unwrap();
        assert_eq!(shown["problems"], json!(["invalid_files"]), "{shown}");
    }
}

#[test]
fn two_spellings_of_one_folder_have_one_reason_in_either_order() {
    for swapped in [false, true] {
        let (_tmp, ws, id) = setup_nested("첨부", "");
        let path = ws.pending.join(&id).join(&ws.manifest);
        let split = "첨부".nfd().collect::<String>();
        let mut manifest: serde_norway::Value =
            serde_norway::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let rows = manifest["files"].as_sequence_mut().unwrap();
        let last = rows.len() - 1;
        assert_eq!(rows[last]["path"], "raw/첨부/two.pdf");
        rows[last]["path"] = format!("raw/{split}/two.pdf").into();
        if swapped {
            rows.swap(last - 1, last);
        }
        fs::write(&path, serde_norway::to_string(&manifest).unwrap()).unwrap();
        refused_only_for(&ws.item_plan(&id).unwrap(), "invalid_files");
    }
}

#[test]
fn nested_files_and_their_folder_can_be_renamed() {
    let renames = "- filed_as: `첨부/one.txt` -> 261226-note-one.txt\n- filed_as: 첨부 -> files\n";
    // The manifest may hold the other Unicode form of the folder name.
    for folder in ["첨부".to_owned(), "첨부".nfd().collect()] {
        let (tmp, ws, id) = setup_nested(&folder, renames);
        let plan = ws.item_plan(&id).unwrap();
        assert_eq!(plan["reason"], "planned", "{plan}");
        assert_eq!(plan["renames"][1]["to"], "files/261226-note-one.txt");
        assert_eq!(plan["renames"][2]["to"], "files/two.pdf");
        let approved = plan["fingerprint"].as_str().unwrap();
        assert_eq!(ws.item_apply(&id, approved).unwrap()["reason"], "applied");
        let target = tmp.path().join("projects/docs/files");
        assert_eq!(
            tree(&target),
            [
                ("261226-note-one.txt".to_owned(), Some("one.txt".into())),
                ("two.pdf".to_owned(), Some("two.pdf".into())),
            ]
        );
    }
    for (rename, reason) in [
        ("other/one.txt -> a.txt", "unknown_rename_source"),
        ("attachments/three.txt -> a.txt", "unknown_rename_source"),
        ("one.txt -> a.txt", "unknown_rename_source"),
        ("attachments/one.txt -> a.md", "invalid_rename"),
        ("attachments/one.txt -> files/a.txt", "invalid_rename"),
        ("attachments/../one.txt -> a.txt", "invalid_rename"),
        ("attachments/one.txt/x -> a.txt", "invalid_rename"),
        ("attachments/ -> files", "invalid_rename"),
        ("attachments -> ../files", "invalid_rename"),
        ("attachments -> Vault", "unsafe_destination"),
    ] {
        let row = format!("- filed_as: {rename}\n");
        let (_tmp, ws, id) = setup_nested("attachments", &row);
        assert_eq!(ws.item_check(&id).unwrap()["reason"], reason, "{rename}");
    }
    // An original folder can have the name of a protected directory too.
    let (_tmp, ws, id) = setup_nested("node_modules", "");
    assert_eq!(ws.item_check(&id).unwrap()["reason"], "unsafe_destination");
    let (_tmp, ws, id) = setup_nested("node_modules", "- filed_as: node_modules -> files\n");
    assert_eq!(ws.item_check(&id).unwrap()["reason"], "valid");
    // Tracked text needs an ASCII path, so its folder needs a name too.
    let (_tmp, ws, id) = setup_nested("첨부", "");
    assert_eq!(ws.item_check(&id).unwrap()["reason"], "missing_rename");
}

#[test]
fn only_the_live_value_files_in_an_unmarked_workspace() {
    for (filing, switch) in [
        ("# absent", "off"),
        ("filing:", "off"),
        ("filing: off", "off"),
        ("filing: 'off'", "off"),
        ("filing: false", "off"),
        ("filing: on", "unknown"),
        ("filing: true", "unknown"),
        ("filing: Live", "unknown"),
        ("filing: ''", "off"),
        ("filing: [live]", "unknown"),
        ("filing: {mode: live}", "unknown"),
    ] {
        let (tmp, _, id) = setup();
        let ws = unmarked(tmp.path(), filing);
        let fingerprint = preview(&ws, &id);
        let before = tree(tmp.path());
        let result = ws.item_apply(&id, &fingerprint).unwrap();
        assert_eq!(result["reason"], "synthetic_required", "{filing}");
        assert_eq!(ws.filing_report().switch, switch, "{filing}");
        assert_eq!(tree(tmp.path()), before, "{filing}");
    }
    // A rehearsal copy must not carry the switch of the real workspace.
    let (tmp, _, id) = setup();
    let ws = unmarked(tmp.path(), "filing: live");
    assert_eq!(ws.filing_report().switch, "live");
    let fingerprint = preview(&ws, &id);
    fs::write(tmp.path().join(".achan-filing"), b"synthetic-v1\n").unwrap();
    let before = tree(tmp.path());
    assert_eq!(
        ws.item_apply(&id, &fingerprint).unwrap()["reason"],
        "switch_conflict"
    );
    assert_eq!(ws.filing_report().switch, "conflict");
    assert_eq!(ws.require_synthetic(), Err(Error::Config));
    assert_eq!(tree(tmp.path()), before);
}

#[test]
fn turning_the_key_off_stops_before_the_next_publish_and_can_resume() {
    // Each name with how often the filing reaches it before the key is off.
    for (stop, nth) in [
        ("staged intent", 1),
        ("intent", 1),
        ("verified", 1),
        ("destination", 1),
        ("staged copy", 1),
        ("published copy", 1),
        ("verified", 2),
        ("done directory", 1),
        ("terminal move", 1),
        ("verified", 3),
        ("terminal status", 1),
        ("verified", 4),
        ("receipt directory", 1),
        ("receipt temp", 1),
        ("receipt prefix", 1),
        ("receipt row", 1),
        ("sync receipt", 1),
    ] {
        let (tmp, _, id) = setup();
        let root = tmp.path();
        let ws = unmarked(root, "filing: live");
        let fingerprint = preview(&ws, &id);
        // Everything a filing publishes. Scratch files stay in the state directory.
        let published = || {
            let mut rows = tree(root);
            rows.retain(|(path, _)| !path.starts_with("inbox/_state/."));
            rows
        };
        let seen = std::cell::RefCell::new(None);
        let count = std::cell::Cell::new(0);
        let stopped = ws.apply_checked(&id, &fingerprint, &|step| {
            count.set(count.get() + usize::from(step == stop));
            if count.get() == nth && seen.borrow().is_none() {
                fs::write(root.join("workspace.config.yaml"), settings("filing: off")).unwrap();
                *seen.borrow_mut() = Some(published());
            }
            Ok(())
        });
        assert!(stopped.is_err(), "{stop}");
        assert_eq!(Some(published()), seen.into_inner(), "{stop}");
        assert_eq!(
            ws.item_apply(&id, &fingerprint).unwrap()["reason"],
            "settings_changed"
        );
        let off = Workspace::load(root).unwrap();
        let started = usize::from(stop != "staged intent");
        assert_eq!(off.filing_report().unfinished, Some(started), "{stop}");
        assert_eq!(
            off.item_apply(&id, &fingerprint).unwrap()["reason"],
            "synthetic_required"
        );
        assert_eq!(off.filing_receipts().unwrap().rows().len(), 1, "{stop}");
        let ws = unmarked(root, "filing: live");
        assert_eq!(
            ws.item_apply(&id, &fingerprint).unwrap()["reason"],
            "applied",
            "{stop}"
        );
        assert_eq!(ws.filing_receipts().unwrap().rows().len(), 2, "{stop}");
        assert_eq!(ws.filing_report().unfinished, Some(0), "{stop}");
    }
}

#[test]
fn an_item_claimed_by_another_tool_is_refused_before_any_write() {
    for (paths, dir) in [
        ("", "inbox/_state/route-claims"),
        ("    claims: held/now\n", "inbox/held/now"),
    ] {
        let (tmp, _, id) = setup();
        let root = tmp.path();
        let config =
            settings("filing: live").replacen("  paths:\n", &format!("  paths:\n{paths}"), 1);
        fs::remove_file(root.join(".achan-filing")).unwrap();
        fs::write(root.join("workspace.config.yaml"), config).unwrap();
        let ws = Workspace::load(root).unwrap();
        let fingerprint = preview(&ws, &id);
        // The first filing in an inbox finds no lock file, and a refusal leaves none.
        fs::remove_file(ws.state.join("achan.lock")).unwrap();
        let stale = ws.item_apply(&id, &"0".repeat(64)).unwrap();
        assert_eq!(stale["reason"], "plan_changed");
        assert!(!ws.state.join("achan.lock").exists());
        let dir = root.join(dir);
        fs::create_dir_all(&dir).unwrap();
        let claim = dir.join("0a1b.json");
        let mine = json!({"claim_id":"0a1b","item_id":id.nfd().collect::<String>()}).to_string();
        let refused = |reason: &str| {
            let before = tree(root);
            for result in [
                ws.item_check(&id).unwrap(),
                ws.item_plan(&id).unwrap(),
                ws.item_apply(&id, &fingerprint).unwrap(),
            ] {
                assert_eq!(result["ok"], false);
                assert_eq!(result["problems"], json!([reason]), "{result}");
            }
            assert_eq!(tree(root), before);
        };
        fs::write(&claim, &mine).unwrap();
        refused("claimed");
        for bad in ["", "{", "[]", r#"{"claim_id":"0a1b"}"#, r#"{"item_id":7}"#] {
            fs::write(&claim, bad).unwrap();
            refused("claims_unreadable");
        }
        fs::remove_file(&claim).unwrap();
        fs::create_dir(&claim).unwrap();
        refused("claims_unreadable");
        fs::remove_dir(&claim).unwrap();
        // A claim on another item and a half-written one hold nothing.
        fs::write(&claim, r#"{"item_id":"another"}"#).unwrap();
        fs::write(dir.join(".0a1b.json.77.tmp"), "{").unwrap();
        assert_eq!(preview(&ws, &id), fingerprint);
        // A claim that appears during a filing stops it.
        let stopped = ws.apply_checked(&id, &fingerprint, &|step| {
            if step == "published copy" {
                fs::write(&claim, &mine).unwrap();
            }
            Ok(())
        });
        assert_eq!(stopped, Err(Error::SourceChanged));
        assert!(ws.pending.join(&id).is_dir());
        assert_eq!(
            ws.item_apply(&id, &fingerprint).unwrap()["reason"],
            "claimed"
        );
        fs::remove_file(&claim).unwrap();
        // So does a claim on a filing that only has its journal left to remove.
        let stopped = ws.apply_checked(&id, &fingerprint, &|step| {
            if step == "publish receipt" {
                return Err(Error::Io);
            }
            Ok(())
        });
        assert_eq!(stopped, Err(Error::Io));
        assert_eq!(ws.filing_receipts().unwrap().rows().len(), 2);
        fs::write(&claim, &mine).unwrap();
        refused("claimed");
        assert_eq!(ws.filing_report().unfinished, Some(1));
        fs::remove_file(&claim).unwrap();
        assert_eq!(
            ws.item_apply(&id, &fingerprint).unwrap()["reason"],
            "already_applied"
        );
        assert_eq!(ws.filing_report().unfinished, Some(0));
    }
}

#[test]
fn unsafe_claims_paths_hold_filing_and_nothing_else() {
    for claims in ["../elsewhere", "/elsewhere", "''"] {
        let (tmp, _, id) = setup();
        let config = CONFIG.replacen(
            "  paths:\n",
            &format!("  paths:\n    claims: {claims}\n"),
            1,
        );
        fs::write(tmp.path().join("workspace.config.yaml"), config).unwrap();
        let ws = Workspace::load(tmp.path()).unwrap();
        assert_eq!(ws.inspect().unwrap().pending, 1);
        assert_eq!(
            ws.item_plan(&id).unwrap()["reason"],
            "claims_unreadable",
            "{claims}"
        );
    }
    #[cfg(unix)]
    {
        let (tmp, ws, id) = setup();
        let outside = tmp.path().join("projects");
        std::os::unix::fs::symlink(outside, ws.state.join("route-claims")).unwrap();
        assert_eq!(ws.item_plan(&id).unwrap()["reason"], "claims_unreadable");
    }
}

#[test]
fn live_filing_keeps_every_other_refusal() {
    for case in [
        "low_confidence",
        "missing_destination",
        "plan_changed",
        "original_changed",
        "rename_proposed",
    ] {
        let (tmp, _, id) = setup();
        let root = tmp.path();
        let ws = unmarked(root, "filing: live");
        let dir = ws.pending.join(&id);
        let fingerprint = preview(&ws, &id);
        let route = |from: &str, to: &str| {
            assert!(ROUTE.contains(from));
            fs::write(dir.join(&ws.route), ROUTE.replace(from, to)).unwrap();
        };
        match case {
            "low_confidence" => route("medium", "low"),
            "missing_destination" => route("- destination: projects/docs/\n", ""),
            "plan_changed" => route("synthetic test", "another reason"),
            "original_changed" => fs::write(dir.join("raw/본문.md"), "edited").unwrap(),
            _ => {
                fs::create_dir(root.join("projects/docs")).unwrap();
                fs::write(root.join("projects/docs/261226-note-primary.md"), "taken").unwrap();
                assert_eq!(ws.item_plan(&id).unwrap()["reason"], case);
            }
        }
        let before = tree(root);
        let result = ws.item_apply(&id, &fingerprint).unwrap();
        assert_eq!(result["ok"], false, "{case}");
        match case {
            // The old approval does not cover the proposed name.
            "rename_proposed" => assert_eq!(result["reason"], "plan_changed"),
            "missing_destination" => (),
            _ => assert_eq!(result["reason"], case),
        }
        assert_eq!(tree(root), before, "{case}");
    }
}

#[test]
fn the_report_counts_routes_that_achan_did_not_write() {
    let (tmp, _, id) = setup();
    let ws = unmarked(tmp.path(), "filing: live");
    let append = |row: Value| {
        let mut rows = fs::read_to_string(&ws.receipts).unwrap();
        rows.push_str(&format!("{row}\n"));
        fs::write(&ws.receipts, rows).unwrap();
    };
    let counts = || {
        let report = ws.filing_report();
        let foreign = report.foreign_routes.unwrap();
        (foreign.total, foreign.after_first_achan)
    };
    assert_eq!(counts(), (0, 0));
    let route = |run: Value| {
        json!({"schema":"inbox-receipt/v1","event":"route","item_id":"other","status":"done",
            "ts":"2026-12-31T00:00:00Z","channel":"incoming","run_id":run})
    };
    append(route(json!("inbox-route:other")));
    assert_eq!(counts(), (1, 0));
    let fingerprint = preview(&ws, &id);
    assert_eq!(ws.item_apply(&id, &fingerprint).unwrap()["ok"], true);
    assert_eq!(counts(), (1, 0));
    append(route(Value::Null));
    append(route(json!("route:short")));
    assert_eq!(counts(), (3, 2));
    fs::write(&ws.receipts, "{").unwrap();
    let report = json!(ws.filing_report());
    assert_eq!(
        report,
        json!({"switch":"live","unfinished":0,"foreign_routes":null})
    );
}
