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
        "raw chunk",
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

#[test]
fn inspect_rechecks_after_item_publish_before_receipt() {
    use std::sync::mpsc::channel;
    use std::time::Duration;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("workspace.config.yaml"),
        include_bytes!("fixtures/workspace.config.yaml"),
    )
    .unwrap();
    let file = root.join("source");
    fs::write(&file, b"synthetic").unwrap();
    let ws = Workspace::load(root).unwrap();
    let (published, wait_for_item) = channel();
    let (resume, wait_for_reader) = channel();
    let timeout = Duration::from_secs(10);
    std::thread::scope(|scope| {
        let writer = &ws;
        let task = scope.spawn(move || {
            writer.import_checked(request(&file), |step| {
                if step == "publish item" {
                    published.send(()).unwrap();
                    wait_for_reader.recv_timeout(timeout).unwrap();
                }
                Ok(())
            })
        });
        wait_for_item.recv_timeout(timeout).unwrap();
        // The writer still owns the lock. Only release it to finish once the
        // first read has actually observed the temporarily missing receipt.
        let report = ws.inspect_checked(|| resume.send(()).unwrap()).unwrap();
        assert_eq!(task.join().unwrap(), Ok(Outcome::Imported));
        assert_eq!((report.pending, report.receipts), (1, 1));
    });
}

#[test]
fn interrupted_or_changed_copy_never_reaches_pending() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("workspace.config.yaml"),
        include_bytes!("fixtures/workspace.config.yaml"),
    )
    .unwrap();
    let file = root.join("source");
    fs::write(&file, vec![7; CHUNK * 3]).unwrap();
    let ws = Workspace::load(root).unwrap();
    let failed = ws.import_checked(request(&file), |step| {
        if step == "raw chunk" {
            return Err(Error::Io);
        }
        Ok(())
    });
    assert_eq!(failed, Err(Error::Io));
    assert!(!ws.receipts.exists());
    assert_eq!(fs::read_dir(&ws.pending).unwrap().count(), 0);
    let changed = ws.import_checked(request(&file), |step| {
        if step == "raw directory" {
            fs::write(&file, b"changed after hashing")?;
        }
        Ok(())
    });
    assert_eq!(changed, Err(Error::SourceChanged));
    assert!(!ws.receipts.exists());
    assert_eq!(fs::read_dir(&ws.pending).unwrap().count(), 0);
    assert_eq!(ws.import(request(&file)), Ok(Outcome::Imported));
    assert_eq!(ws.import(request(&file)), Ok(Outcome::Duplicate));
    let report = ws.inspect().unwrap();
    assert_eq!((report.pending, report.receipts), (1, 1));
}

#[test]
fn digest_reader_requests_at_most_one_fixed_chunk() {
    struct Bounded(usize);
    impl Read for Bounded {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            assert!(buf.len() <= 64 * 1024);
            let count = self.0.min(buf.len());
            buf[..count].fill(0);
            self.0 -= count;
            Ok(count)
        }
    }
    let n = 4 * CHUNK + 1;
    let digest = stream_digest(Bounded(n), std::io::sink(), || Ok(())).unwrap();
    assert_eq!(digest, hash(&vec![0; n]));
}
