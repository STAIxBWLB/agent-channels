#!/usr/bin/env python3
"""Offline check of the folder in which the Kakao queue helper writes its request."""
import os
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
                              cwd=base, env={**os.environ, "HOME": str(base), "USERPROFILE": str(base)}, capture_output=True, text=True, timeout=20)

    def test_hash_is_a_comment_only_outside_quotes(self):
        # Relative roots keep the temporary path, which may itself contain " #", out of the YAML.
        for value, folder in [
            ('"Project #1/relay"', "Project #1/relay"),
            ("'Project #1/relay'", "Project #1/relay"),
            ('"Project #1/relay" # the "old" one', "Project #1/relay"),
            ('"relay" # note', "relay"),
            ("relay # note", "relay"),
            ("relay\t# note", "relay"),
            ("'null'", "null"),
            ("relay#1", "relay#1"),
            ("Project #1/relay", "Project #1/relay"),
            (" #1/relay", " #1/relay"),
            ("Project 'A'", "Project 'A'"),
            ("Project 'A' # note", "Project 'A'"),
            ("'Owner''s #1/relay' # it's", "Owner's #1/relay"),
            ("relay", "relay"),
        ]:
            with self.subTest(value=value), tempfile.TemporaryDirectory() as tmp:
                base = Path(tmp).resolve()
                result = self.queue(base, f"io:\n  providers:\n    kakao:\n      relay_root: {value}\n")
                self.assertEqual(result.returncode, 0, result.stderr)
                queued = [path.parent.relative_to(base).as_posix() for path in base.rglob("*.json")]
                self.assertEqual(queued, [f"{folder}/outbox/pending"])

    def test_a_comment_after_a_key_is_no_value(self):
        for root in [
            "relay_root: # configure later",
            "relay_root: ~",
            "relay_root: null # configure later",
            "relay_root: # on the next line\n        relay",
            "relay_root: # configure later\n      notes: |\n        relay_root: example",
            "relay_root:\n      notes: >- # text\n\n        relay_root: example",
            "relay_root: # configure later\n      notes: &sample |\n        relay_root: example",
            "relay_root: # configure later\n    \"other\":\n      relay_root: example",
            "rooms:\n      - name: a\n    # c\n        relay_root: example",
            "relay_root: |\n        example",
            "relay_root: # configure later\n    text:\n        |\n      relay_root: example",
            'relay_root: # configure later\n      notes: "sample\n      relay_root: example\n      "',
            "relay_root: # configure later\n      rooms: [\n      relay_root: example\n      ]",
            "relay_root: &root example",
            "relay_root: !!str example",
            "relay_root:example",
            "relay_root: 'example\n        #1/relay'",
            'relay_root: "example\n        #1/relay"',
            'relay_root: "example\\tone"',
            "relay_root: example\n        folder",
        ]:
            with self.subTest(root=root), tempfile.TemporaryDirectory() as tmp:
                base = Path(tmp).resolve()
                # Home is inside the folder too, so that no "~" can leave it unseen.
                result = self.queue(base, f"io:\n  providers:\n    kakao: # c\n      {root}\n")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("relay_root_not_configured", result.stderr)
                self.assertEqual([path.name for path in base.iterdir()], ["workspace.config.yaml"])
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            result = self.queue(base, "io: # a\n  providers: # b\n    kakao: # c\n      notes: |\n        text\n      relay_root: relay\n")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(len(list((base / "relay/outbox/pending").glob("*.json"))), 1)


if __name__ == "__main__":
    unittest.main()
