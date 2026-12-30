#!/usr/bin/env python3
"""Offline check of the folder in which the Kakao queue helper writes its request."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "skills/achan-send/scripts/kakao_send.py"


class RelayRoot(unittest.TestCase):
    def test_hash_is_a_comment_only_outside_quotes(self):
        # Relative roots keep the temporary path, which may itself contain " #", out of the YAML.
        for value, folder in [
            ('"Project #1/relay"', "Project #1/relay"),
            ("'Project #1/relay'", "Project #1/relay"),
            ('"Project #1/relay" # the "old" one', "Project #1/relay"),
            ('"relay" # note', "relay"),
            ("relay # note", "relay"),
            ("relay#1", "relay#1"),
            ("relay", "relay"),
        ]:
            with self.subTest(value=value), tempfile.TemporaryDirectory() as tmp:
                base = Path(tmp).resolve()
                (base / "workspace.config.yaml").write_text(
                    f"io:\n  providers:\n    kakao:\n      relay_root: {value}\n", encoding="utf-8")
                result = subprocess.run([sys.executable, "-IB", SCRIPT, "--work", base, "--chat", "room", "--text", "hi"],
                                        cwd=base, capture_output=True, text=True, timeout=20)
                self.assertEqual(result.returncode, 0, result.stderr)
                queued = [path.parent.relative_to(base).as_posix() for path in base.rglob("*.json")]
                self.assertEqual(queued, [f"{folder}/outbox/pending"])


if __name__ == "__main__":
    unittest.main()
