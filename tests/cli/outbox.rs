use super::*;
use sha2::{Digest, Sha256};

const CLEAN: &[u8] = include_bytes!("../fixtures/sanitize/clean.pdf");
const DIRTY: &[u8] = include_bytes!("../fixtures/sanitize/classic.pdf");
const SOURCE: &str = "SYNTHETIC_SECRET.pdf";
const OUT: &str = "공유 사본.pdf";

fn stage(root: &Path, source: &str, name: Option<&str>, code: i32) -> Value {
    let mut cmd = achan(root);
    cmd.args(["outbox", "stage", source, "--json"]);
    if let Some(name) = name {
        cmd.args(["--as", name]);
    }
    let output = cmd.output().unwrap();
    for stream in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains(OUT));
    }
    let result: Value = serde_json::from_str(&check(output, code)).unwrap();
    assert_eq!(result["ok"], code == 0, "{result}");
    result
}

#[test]
fn staged_copy_is_private_replayable_and_independent_of_the_original() {
    let tmp = fixture();
    let root = tmp.path();
    let source = root.join(SOURCE);
    let target = root.join("delivery/files").join(OUT);
    let records = root.join("delivery/staged");
    fs::write(&source, CLEAN).unwrap();
    let run = || stage(root, SOURCE, Some(OUT), 0);
    let first = run();
    assert_eq!(first["reason"], "staged");
    assert_eq!(
        first["sha256"],
        format!("sha256:{:x}", Sha256::digest(CLEAN))
    );
    assert_eq!(fs::read(&source).unwrap(), CLEAN);
    assert_eq!(fs::read(&target).unwrap(), CLEAN);
    let receipt = fs::read_dir(records)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let text = fs::read_to_string(&receipt).unwrap();
    assert!(!text.contains(OUT) && !text.contains(SECRET));
    let row: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(row["sha256"], first["sha256"]);
    #[cfg(unix)]
    for file in [&receipt, &target] {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o077, 0);
    }
    let saved = snapshot(root);
    assert_eq!(run()["reason"], "already_staged");
    assert_eq!(snapshot(root), saved);
    // An interruption between the publication and the receipt leaves a good copy.
    fs::remove_file(&receipt).unwrap();
    assert_eq!(run()["reason"], "staged");
    assert_eq!(snapshot(root), saved);
    fs::write(&target, BODY).unwrap();
    stage(root, SOURCE, Some(OUT), 1);
    assert_eq!(fs::read_to_string(&target).unwrap(), BODY);
    assert_eq!(fs::read(&source).unwrap(), CLEAN);
}

#[test]
fn unsafe_names_unclean_payloads_and_edited_receipts_never_replace_files() {
    let tmp = fixture();
    let root = tmp.path();
    let file = root.join(SOURCE);
    fs::write(&file, DIRTY).unwrap();
    assert_eq!(stage(root, SOURCE, None, 1)["reason"], "unclean_attachment");
    assert_eq!(fs::read(&file).unwrap(), DIRTY);
    fs::write(&file, CLEAN).unwrap();
    for name in [
        "../escaped.pdf",
        "quoted\"name.pdf",
        "other.png",
        ".hidden.pdf",
        "a/b.pdf",
    ] {
        stage(root, SOURCE, Some(name), 1);
    }
    stage(root, file.to_str().unwrap(), None, 1);
    stage(root, "missing/../SYNTHETIC_SECRET.pdf", None, 1);
    assert!(!root.join("delivery/files").exists());
    stage(root, SOURCE, None, 0);
    let receipt = fs::read_dir(root.join("delivery/staged"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(&receipt, BODY).unwrap();
    let saved = snapshot(root);
    stage(root, SOURCE, None, 1);
    assert_eq!(snapshot(root), saved);
}

#[cfg(unix)]
#[test]
fn stage_refuses_links_in_sources_targets_and_records() {
    use std::os::unix::fs::symlink;
    let tmp = fixture();
    let root = tmp.path();
    let remote = tempfile::tempdir().unwrap();
    fs::write(remote.path().join(SOURCE), CLEAN).unwrap();
    let outside = snapshot(remote.path());
    symlink(remote.path(), root.join("linked")).unwrap();
    stage(root, "linked/SYNTHETIC_SECRET.pdf", None, 1);
    fs::write(root.join(SOURCE), CLEAN).unwrap();
    let dir = root.join("delivery");
    fs::create_dir_all(&dir).unwrap();
    for segment in ["files", "staged"] {
        let link = dir.join(segment);
        symlink(remote.path(), &link).unwrap();
        stage(root, SOURCE, Some(OUT), 1);
        fs::remove_file(link).unwrap();
    }
    symlink(remote.path().join(SOURCE), dir.join("files").join(OUT)).unwrap();
    stage(root, SOURCE, Some(OUT), 1);
    assert_eq!(outside, snapshot(remote.path()));
}
