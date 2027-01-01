#!/usr/bin/env python3
"""Offline check of the folder in which the Kakao queue helper writes its request."""
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "skills/achan-send/scripts/kakao_send.py"


def queue(base, config):
    """Run the script on this configuration. Return its result and the folders that got a request."""
    (base / "workspace.config.yaml").write_text(config, encoding="utf-8")
    result = subprocess.run([sys.executable, "-IB", SCRIPT, "--work", base, "--chat", "room", "--text", "hi"],
                            cwd=base, capture_output=True, text=True, timeout=20)
    return result, [path.parent.relative_to(base).as_posix() for path in base.rglob("*.json")]


class RelayRoot(unittest.TestCase):
    def test_postponed_annotations(self):
        resolve = runpy.run_path(str(SCRIPT))["resolve_relay_root"]
        self.assertEqual(resolve.__annotations__["override"], "str | None")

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
                result, queued = queue(base, f"io:\n  providers:\n    kakao:\n      relay_root: {value}\n")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(queued, [f"{folder}/outbox/pending"])

    def test_comment_right_after_a_section_keeps_its_keys(self):
        with tempfile.TemporaryDirectory() as tmp:
            result, queued = queue(Path(tmp).resolve(), "io: # a\n  providers:  # b\n    kakao: # c\n      relay_root: relay\n")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(queued, ["relay/outbox/pending"])

    def test_comment_right_after_the_root_is_no_value(self):
        with tempfile.TemporaryDirectory() as tmp:
            result, queued = queue(Path(tmp).resolve(), "io:\n  providers:\n    kakao:\n      relay_root: # configure later\n")
            self.assertEqual(result.returncode, 1)
            self.assertIn("relay_root_not_configured", result.stderr)
            self.assertEqual(queued, [])


if __name__ == "__main__":
    unittest.main()
