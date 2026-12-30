#!/usr/bin/env python3
"""Offline check of the folder in which the Kakao queue helper writes its request."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "skills/achan-send/scripts/kakao_send.py"


class RelayRoot(unittest.TestCase):
    def queue(self, base, config):
        (base / "workspace.config.yaml").write_text(config, encoding="utf-8")
        return subprocess.run([sys.executable, "-IB", SCRIPT, "--work", base, "--chat", "room", "--text", "hi"],
                              cwd=base, capture_output=True, text=True, timeout=20)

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
                result = self.queue(base, f"io:\n  providers:\n    kakao:\n      relay_root: {value}\n")
                self.assertEqual(result.returncode, 0, result.stderr)
                queued = [path.parent.relative_to(base).as_posix() for path in base.rglob("*.json")]
                self.assertEqual(queued, [f"{folder}/outbox/pending"])

    def test_a_comment_after_a_key_is_no_value(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            result = self.queue(base, "io:\n  providers:\n    kakao:\n      relay_root: # configure later\n")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("relay_root_not_configured", result.stderr)
            self.assertEqual([path.name for path in base.iterdir()], ["workspace.config.yaml"])
            result = self.queue(base, "io: # a\n  providers: # b\n    kakao: # c\n      relay_root: relay\n")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(len(list((base / "relay/outbox/pending").glob("*.json"))), 1)


if __name__ == "__main__":
    unittest.main()
