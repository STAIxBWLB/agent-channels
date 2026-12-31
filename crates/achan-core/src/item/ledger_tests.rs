use super::*;
use crate::{Drop, linkless_tempdir};
use std::io::Write;

#[test]
fn filing_ledger_conflict_is_recoverable() {
    let tmp = linkless_tempdir();
    let root = tmp.path();
    fs::write(
        root.join("workspace.config.yaml"),
        include_bytes!("../../../../tests/fixtures/workspace.config.yaml"),
    )
    .unwrap();
    fs::write(root.join(".achan-filing"), "synthetic-v1\n").unwrap();
    fs::create_dir(root.join("projects")).unwrap();
    let ws = Workspace::load(root).unwrap();
    let source = root.join("note.txt");
    fs::write(&source, "synthetic original").unwrap();
    ws.import(Drop {
        file: &source,
        channel: "incoming",
        provider_id: None,
    })
    .unwrap();
    let id = ws.pending_ids().unwrap().remove(0);
    let pending = ws.pending.join(&id);
    fs::write(
        pending.join(&ws.summary),
        r#"---
title: Note
description: A synthetic filing test.
source: synthetic
received: "2026-12-31"
type: memo
project: demo
domain: projects
topics: ["[[projects]]"]
keywords: []
entities: []
---
## 요약
검증용 자료
## 핵심
원본 한 건
## 실행
보관
"#,
    )
    .unwrap();
    fs::write(
        pending.join(&ws.route),
        "## Destination (schema)\n- destination: projects/docs/\n- project: demo\n\
         - classification: info\n- confidence: high\n- rationale: synthetic\n",
    )
    .unwrap();
    let plan = ws.item_plan(&id).unwrap();
    let fingerprint = plan["fingerprint"].as_str().expect("ready to file");
    let foreign = r#"{"schema":"inbox-receipt/v1","event":"ingest","item_id":"other"}"#;
    let before = fs::read_to_string(&ws.receipts).unwrap();
    let result = ws.apply_checked(&id, fingerprint, &|step| {
        if step == "sync receipt" {
            let mut writer = fs::OpenOptions::new().append(true).open(&ws.receipts)?;
            writeln!(writer, "{foreign}")?;
        }
        Ok(())
    });
    assert_eq!(result, Err(Error::Conflict));
    let journal = ws.filing_pin(&id);
    assert_eq!(digest(fs::read(&journal).unwrap()), fingerprint);
    assert!(!pending.exists());
    let original = ws.terminal[0].join(&id).join(&ws.raw).join("note.txt");
    let copy = root.join("projects/docs/note.txt");
    assert_eq!(fs::read_to_string(original).unwrap(), "synthetic original");
    assert_eq!(fs::read_to_string(&copy).unwrap(), "synthetic original");
    let prefix = format!("{before}{foreign}\n");
    assert_eq!(fs::read_to_string(&ws.receipts).unwrap(), prefix);

    assert_eq!(
        ws.item_apply(&id, fingerprint).unwrap()["reason"],
        "applied"
    );
    assert!(!journal.exists());
    assert_eq!(
        ws.item_apply(&id, fingerprint).unwrap()["reason"],
        "already_applied"
    );
    let ledger = ws.filing_receipts().unwrap();
    assert!(ledger.as_bytes().starts_with(prefix.as_bytes()));
    assert_eq!(ledger.rows().len(), 3);
    let route = &ledger.rows()[2];
    assert_eq!(route["event"], "route");
    assert_eq!(route["item_id"], id);
    assert_eq!(route["run_id"], format!("route:{fingerprint}"));
    assert_eq!(fs::read_to_string(copy).unwrap(), "synthetic original");
}
