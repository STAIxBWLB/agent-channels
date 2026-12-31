"""Exercise docs/filing-lock.md against the actual CLI in a synthetic inbox."""

import json
import os
import subprocess
import sys
import tempfile
import time
from collections import Counter
from pathlib import Path

if sys.platform == "linux" and Path("/proc/locks").is_file():
    import fcntl
else:
    raise SystemExit("The strict filing lock test requires Linux with /proc/locks")

REPO = Path(__file__).resolve().parents[1]
ACHAN = (Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target")) / "debug/achan").resolve()
ROUNDS = 24
SUMMARY = """---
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
"""
ROUTE = """## Destination (schema)
- destination: projects/docs/
- project: demo
- classification: info
- confidence: high
- rationale: synthetic
"""


def observe_lock(child, lock, waiting):
    """Match the child and the open file, even if another workspace is busy."""
    info = os.fstat(lock.fileno())
    device = f"{os.major(info.st_dev):02x}:{os.minor(info.st_dev):02x}"
    target = ["FLOCK", "ADVISORY", "WRITE", str(child.pid), f"{device}:{info.st_ino}", "0", "EOF"]
    if waiting:
        target.insert(0, "->")
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        with open("/proc/locks", encoding="ascii") as records:
            if any(line.split()[1:] == target for line in records):
                return
        if child.poll() is not None:
            if not waiting and child.returncode == 0:
                return  # A fast publisher can finish before the first sample.
            break
        time.sleep(0.001)
    state = "waiting for" if waiting else "holding"
    raise AssertionError(f"did not observe item apply {state} achan.lock")


def acquire_after_cli(lock):
    """Count a wait only if the kernel actually refused the partner the lock."""
    deadline = time.monotonic() + 5
    waited = False
    while time.monotonic() < deadline:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return waited
        except BlockingIOError:
            waited = True
            time.sleep(0.001)
    raise AssertionError("partner could not acquire achan.lock")


def partner(root, index, args, partner_first):
    """Exercise both sides of the lock and always open the ledger after acquisition."""
    state = root / "inbox/_state"
    flags = os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW
    waited = False
    with os.fdopen(os.open(state / "achan.lock", flags, 0o600), "r+b") as lock:
        if partner_first:
            fcntl.flock(lock, fcntl.LOCK_EX)
        with subprocess.Popen(args, cwd=root, stdout=subprocess.PIPE) as child:
            try:
                observe_lock(child, lock, waiting=partner_first)
                if not partner_first:
                    waited = acquire_after_cli(lock)
                row = {"schema": "inbox-receipt/v1", "event": "ingest", "item_id": f"partner-{index}"}
                with (state / "index.jsonl").open("a", encoding="utf-8") as ledger:
                    ledger.write(json.dumps(row) + "\n")
                    ledger.flush()
                    os.fsync(ledger.fileno())
                fcntl.flock(lock, fcntl.LOCK_UN)
                output, _ = child.communicate(timeout=10)
                assert child.returncode == 0 and json.loads(output)["reason"] == "applied", output
            finally:
                if child.poll() is None:
                    child.kill()
    return waited


def prepare(root, index):
    def run(*args):
        command = [ACHAN, "--workspace", root, *args, "--json"]
        return json.loads(subprocess.check_output(command, cwd=root, timeout=10))

    source = root / f"note-{index}.txt"
    # Give the observer time to see the CLI holding the lock during copying.
    source.write_bytes(f"synthetic original {index}".encode() + bytes(256 * 1024))
    result = run("drop", "import", source.name, "--channel", "incoming")
    assert result["outcome"] == "imported", result
    (item,) = (root / "inbox/items/pending").iterdir()
    (item / "summary.md").write_text(SUMMARY, encoding="utf-8")
    (item / "route.md").write_text(ROUTE, encoding="utf-8")
    return item.name, run("item", "plan", item.name)["fingerprint"]


def main():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        config = REPO / "tests/fixtures/workspace.config.yaml"
        (root / "workspace.config.yaml").write_bytes(config.read_bytes())
        (root / ".achan-filing").write_bytes(b"synthetic-v1\n")
        (root / "projects").mkdir()
        expected = []
        partner_waits = 0
        for index in range(ROUNDS):
            item, fingerprint = prepare(root, index)
            args = [
                ACHAN, "--workspace", root, "item", "apply", item,
                "--fingerprint", fingerprint, "--json",
            ]
            partner_waits += partner(root, index, args, partner_first=index % 2 == 0)
            expected.extend([("intake", item), ("ingest", f"partner-{index}"), ("route", item)])

        ledger = root / "inbox/_state/index.jsonl"
        rows = [json.loads(line) for line in ledger.read_bytes().splitlines()]
        actual = [(row["event"], row["item_id"]) for row in rows]
        assert Counter(actual) == Counter(expected), (actual, expected)
        assert partner_waits, "no contention observed while the CLI held achan.lock"
        print(
            f"{ROUNDS // 2} CLI waits, {partner_waits} partner waits, "
            f"{len(rows)} receipts, each present exactly once"
        )


if __name__ == "__main__":
    main()
