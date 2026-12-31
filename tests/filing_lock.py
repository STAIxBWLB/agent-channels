"""Exercise docs/filing-lock.md against the actual CLI in a synthetic inbox."""

import fcntl
import json
import os
import subprocess
import tempfile
from contextlib import contextmanager
from pathlib import Path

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


@contextmanager
def partner(root, index):
    """Append one independent receipt, letting the test start achan while locked."""
    state = root / "inbox/_state"
    flags = os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW
    with os.fdopen(os.open(state / "achan.lock", flags, 0o600), "r+b") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield
        row = {"schema": "inbox-receipt/v1", "event": "ingest", "item_id": f"partner-{index}"}
        with (state / "index.jsonl").open("a", encoding="utf-8") as ledger:
            ledger.write(json.dumps(row) + "\n")
            ledger.flush()
            os.fsync(ledger.fileno())
        fcntl.flock(lock, fcntl.LOCK_UN)


def prepare(root, index):
    def run(*args):
        command = [ACHAN, "--workspace", root, *args, "--json"]
        return json.loads(subprocess.check_output(command, cwd=root, timeout=10))

    source = root / f"note-{index}.txt"
    source.write_text(f"synthetic original {index}", encoding="utf-8")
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
        for index in range(ROUNDS):
            item, fingerprint = prepare(root, index)
            args = [
                ACHAN, "--workspace", root, "item", "apply", item,
                "--fingerprint", fingerprint, "--json",
            ]
            with partner(root, index):
                child = subprocess.Popen(args, cwd=root, stdout=subprocess.PIPE)
                try:
                    child.wait(timeout=0.05)
                except subprocess.TimeoutExpired:
                    pass  # The exclusive lock is still held.
                else:
                    raise AssertionError("item apply finished while the partner held achan.lock")
            try:
                output, _ = child.communicate(timeout=10)
            except subprocess.TimeoutExpired:
                child.kill()
                child.communicate()
                raise
            assert child.returncode == 0 and json.loads(output)["reason"] == "applied", output
            expected.extend([("intake", item), ("ingest", f"partner-{index}"), ("route", item)])

        ledger = root / "inbox/_state/index.jsonl"
        rows = [json.loads(line) for line in ledger.read_bytes().splitlines()]
        actual = [(row["event"], row["item_id"]) for row in rows]
        assert len(set(actual)) == len(actual), "repeated receipt"
        assert actual == expected, (actual, expected)
        print(f"{ROUNDS} concurrent filings, {len(rows)} receipts, each present exactly once")


if __name__ == "__main__":
    main()
