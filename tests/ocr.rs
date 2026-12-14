use std::process::Command;

#[test]
fn help_describes_page_selection_and_outputs() {
    let out = Command::new(env!("CARGO_BIN_EXE_achan"))
        .args(["ocr", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    for flag in ["--pages", "--clip", "--lang", "--flag", "ocr-*"] {
        assert!(text.contains(flag));
    }
}

#[test]
fn missing_file_explains_how_to_supply_it() {
    let out = Command::new(env!("CARGO_BIN_EXE_achan"))
        .arg("ocr")
        .output()
        .unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    let why = String::from_utf8(out.stderr).unwrap();
    assert!(why.contains("missing OCR file") && why.contains("achan ocr <file>"));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn no_native_engine_means_no_side_effects() {
    let root = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_achan"))
        .current_dir(root.path())
        .args(["ocr", "SECRET.png"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let why = String::from_utf8(out.stderr).unwrap();
    assert!(why.contains("macOS") && !why.contains("SECRET"));
    assert_eq!(root.path().read_dir().unwrap().count(), 0);
}

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use serde_json::{Value, json};
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    const SCAN: &str = include_str!("fixtures/ocr/scan.jsonl");
    const TEXT: &str = include_str!("fixtures/ocr/text.jsonl");

    fn run(root: &Path, args: &[&str], success: bool) -> String {
        let out = Command::new("/usr/bin/sandbox-exec")
            .args([
                "-p",
                "(version 1)(allow default)(deny network*)",
                env!("CARGO_BIN_EXE_achan"),
                "ocr",
            ])
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        for stream in [&out.stdout, &out.stderr] {
            let text = String::from_utf8_lossy(stream);
            for marker in [
                "SECRET", "GREEN", "HIDDEN", "PAPER", "PRIVATE", "ORANGE", "YELLOW", "Q0Il1O8B",
            ] {
                assert!(!text.contains(marker), "source exposed by diagnostic");
            }
        }
        assert_eq!(out.status.success(), success, "unexpected OCR exit status");
        if success {
            assert!(out.stderr.is_empty(), "unexpected framework diagnostics");
            String::from_utf8(out.stdout).unwrap()
        } else {
            assert!(out.stdout.is_empty() && !out.stderr.is_empty());
            String::from_utf8(out.stderr).unwrap()
        }
    }

    fn extract(root: &Path, args: &[&str], counts: [u64; 4]) -> PathBuf {
        let mut args = args.to_vec();
        args.push("--json");
        let value: Value = serde_json::from_str(&run(root, &args, true)).unwrap();
        let dir = value["directory"].as_str().unwrap();
        assert!(dir.starts_with("ocr-") && !dir.contains('/'));
        let [pages, lines, crops, calls] = counts;
        assert_eq!(
            value,
            json!({"directory":dir, "pages":pages, "lines":lines,
                               "crops":crops, "vision_calls":calls})
        );
        let directory = root.join(dir);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            directory.metadata().unwrap().permissions().mode() & 0o077,
            0
        );
        let file_count = if args.contains(&"--clip") { 1 } else { 3 };
        assert_eq!(directory.read_dir().unwrap().count(), file_count);
        assert_eq!(
            directory.join("crops").read_dir().unwrap().count() as u64,
            crops
        );
        directory
    }

    fn compare(dir: &Path, reference: &str, page: Option<u64>) {
        let draft = fs::read_to_string(dir.join("draft.ocr.md")).unwrap();
        let records = fs::read_to_string(dir.join("draft.ocr.jsonl")).unwrap();
        assert_eq!(records.lines().count(), reference.lines().count());
        for (record, expected) in records.lines().zip(reference.lines()) {
            let line: Value = serde_json::from_str(record).unwrap();
            let mut golden: Value = serde_json::from_str(expected).unwrap();
            if let Some(p) = page {
                golden["page"] = json!(p);
            }
            for key in ["page", "source", "text"] {
                assert!(line[key] == golden[key], "unexpected {key}");
            }
            assert!(draft.contains(golden["text"].as_str().unwrap()));
            for key in ["x", "y", "w", "h"] {
                let delta = line[key].as_f64().unwrap() - golden[key].as_f64().unwrap();
                assert!(delta.abs() <= 0.025, "{key} differs by {delta}");
            }
            let conf = line["conf"].as_f64().unwrap();
            assert!((0.0..=1.0).contains(&conf));
            assert!(
                line["alts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(Value::is_string)
            );
            if golden["source"] == "text-layer" {
                assert_eq!(conf, 1.);
                assert_eq!(line["alts"], json!([]));
            }
        }
    }

    fn fixture(script: &str, root: &Path, args: &[&Path]) {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/ocr")
            .join(script);
        assert!(
            Command::new("xcrun")
                .arg("swift")
                .arg(source)
                .arg(root)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }

    fn check_default_threshold(root: &Path) {
        // Model confidence on obscured strokes varies between macOS revisions.
        // Check the decision for every observed value, including the cutoff.
        let report: Value = serde_json::from_str(&run(
            root,
            &["columns.png", "--lang", "en-US", "--json"],
            true,
        ))
        .unwrap();
        let dir = root.join(report["directory"].as_str().unwrap());
        let draft = fs::read_to_string(dir.join("draft.ocr.md")).unwrap();
        assert!(draft.lines().any(|s| s.contains(" | ")));
        let lines = fs::read_to_string(dir.join("draft.ocr.jsonl")).unwrap();
        let mut expected = 0;
        for (i, row) in lines.lines().enumerate() {
            let line: Value = serde_json::from_str(row).unwrap();
            let low = line["conf"].as_f64().unwrap() <= 0.3;
            let path = format!("crops/p01-l{:02}.png", i + 1);
            assert_eq!(dir.join(&path).is_file(), low);
            if low {
                expected += 1;
                assert_eq!(line["crop"], path);
            } else {
                assert!(line.get("crop").is_none());
            }
        }
        assert_eq!(report["crops"], expected);
    }

    #[test]
    fn synthetic_lines_layers_and_crops_offline() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fixture("make.swift", root, &[]);
        let text = extract(
            root,
            &["text.pdf", "--pages", "1-2,1", "--flag", "1"],
            [2, 2, 0, 0],
        );
        compare(&text, TEXT, None);
        // Exercise the default Korean and English hints on a raster input.
        extract(root, &["scan.png", "--flag", "1"], [1, 2, 2, 1]);
        let scan = extract(
            root,
            &["scan.png", "--lang", "en-US", "--flag", "1"],
            [1, 2, 2, 1],
        );
        compare(&scan, SCAN, None);
        let selected = extract(
            root,
            &[
                "mixed.pdf",
                "--pages",
                "2",
                "--lang",
                "en-US",
                "--flag",
                "1",
            ],
            [1, 2, 2, 1],
        );
        compare(&selected, SCAN, Some(2));
        let draft = fs::read_to_string(selected.join("draft.ocr.md")).unwrap();
        assert!(draft.contains("## Page 2") && !draft.contains("HIDDEN"));
        assert!(selected.join("crops/p02-l01.png").is_file());
        assert!(selected.join("crops/p02-l02.png").is_file());
        let clip = extract(root, &["scan.png", "--clip", "1:0.5-1"], [1, 0, 1, 0]);
        assert!(!clip.join("draft.ocr.jsonl").exists());
        fixture("check.swift", root, &[&scan, &clip]);
        check_default_threshold(root);
        let pdf_clip = extract(root, &["text.pdf", "--clip", "2:0.5-1"], [1, 0, 1, 0]);
        assert!(pdf_clip.join("crops/clip-p02.png").is_file());
        let plain = run(root, &["text.pdf", "--pages", "2"], true);
        assert!(plain.contains("ocr-"));
        let original = root.read_dir().unwrap().count();
        fs::write(root.join("PRIVATE.png"), b"SECRET PLAN").unwrap();
        std::os::unix::fs::symlink("scan.png", root.join("link.png")).unwrap();
        for args in [
            vec!["PRIVATE.png"],
            vec!["link.png"],
            vec!["../scan.png"],
            vec!["text.pdf", "--pages", "3"],
            vec!["scan.png", "--clip", "1:0.5-0.4"],
            vec!["scan.png", "--flag", "NaN"],
            vec!["mixed.pdf", "--lang", "PRIVATE"],
        ] {
            run(root, &args, false);
        }
        assert_eq!(root.read_dir().unwrap().count(), original + 2);
    }
}
