use super::*;
use std::process::Command;

const PREFIX: &str = r#"{"schema":"inbox-receipt/v1","event":"ingest","item_id":"old"}"#;
const CURSORS: &[u8] = include_bytes!("fixtures/cursors.jsonl");

fn request(file: &Path) -> Drop<'_> {
    Drop {
        file,
        channel: "incoming",
        provider_id: None,
    }
}

#[test]
fn crash_writer() {
    let Ok(stop) = std::env::var("TEST_ACHAN_STOP") else {
        return;
    };
    let ws = Workspace::load(Path::new(".")).unwrap();
    ws.import_checked(request(Path::new("source")), |step| {
        // Bypass Drop cleanup, including that of the temporary files and lock.
        if step == stop {
            std::process::exit(42);
        }
        Ok(())
    })
    .unwrap();
    panic!("checkpoint missing");
}

#[test]
fn replay_after_every_write_boundary() {
    for stop in [
        "state",
        "lock",
        "pending",
        "staging directory",
        "raw directory",
        "raw file",
        "manifest",
        "publish item",
        "sync pending",
        "receipt directory",
        "receipt temp",
        "receipt prefix",
        "receipt row",
        #[cfg(unix)]
        "receipt permissions",
        "sync receipt",
        "publish receipt",
        "sync state",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(
            root.join("workspace.config.yaml"),
            include_bytes!("fixtures/workspace.config.yaml"),
        )
        .unwrap();
        let file = root.join("source");
        fs::write(&file, b"SYNTHETIC_BODY").unwrap();
        let state = root.join("inbox/_state");
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join("index.jsonl"), PREFIX).unwrap();
        fs::write(state.join("sync-cursors.jsonl"), CURSORS).unwrap();

        let result = Command::new(std::env::current_exe().unwrap())
            .current_dir(root)
            .env("TEST_ACHAN_STOP", stop)
            .args(["--exact", "import::interrupt::crash_writer"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(42), "{stop}");
        assert!(result.stderr.is_empty());
        let ws = Workspace::load(root).unwrap();
        let (before, _, pending) = ws.read(false).unwrap();
        assert!(before.rows().len() == 1 || pending.len() == 1);
        if before.rows().len() == 1 && pending.len() == 1 {
            assert!(matches!(ws.inspect(), Err(Error::MissingReceipt)));
        }
        let outcome = ws.import(request(&file)).unwrap();
        let expected = match stop {
            "publish receipt" | "sync state" => Outcome::Duplicate,
            "publish item"
            | "sync pending"
            | "receipt directory"
            | "receipt temp"
            | "receipt prefix"
            | "receipt row"
            | "receipt permissions"
            | "sync receipt" => Outcome::Recovered,
            _ => Outcome::Imported,
        };
        assert_eq!(outcome, expected, "{stop}");
        assert_eq!(ws.import(request(&file)).unwrap(), Outcome::Duplicate);
        let (log, cursors, items) = ws.read(true).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(cursors.as_bytes(), CURSORS);
        assert!(log.as_bytes().starts_with(format!("{PREFIX}\n").as_bytes()));
        assert_eq!(log.rows().len(), 2);
        let row = &log.rows()[1];
        assert_eq!(row["event"], "intake");
        assert_eq!(row["item_id"], items[0].field("id"));
        assert_eq!(
            row["dedupe_key"],
            format!("sha256:{}", hash(b"SYNTHETIC_BODY"))
        );
        ws.verify_raw(&items[0]).unwrap();
    }
}
