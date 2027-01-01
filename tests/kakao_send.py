#!/usr/bin/env python3
"""Offline checks for the Kakao queue helper's configuration and output folder."""
from codecs import BOM_UTF8
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "skills/achan-send/scripts/kakao_send.py"
PREFIX = "io:\n  providers:\n    kakao:\n      relay_root:"
CONFIG = PREFIX + " relay\n"


def queue(base, config, *args, work=None):
    """Run the script on this configuration. Return its result and the folders that got a request."""
    if work is None:
        work = base
    if config is not None:
        data = config.encode("utf-8") if isinstance(config, str) else config
        (work / "workspace.config.yaml").write_bytes(data)
    result = subprocess.run([sys.executable, "-IB", SCRIPT, "--work", work, "--chat", "room", "--text", "hi", *args],
                            cwd=base, capture_output=True, text=True, timeout=20)
    return result, [path.parent.relative_to(base).as_posix() for path in base.rglob("*.json")]


class RelayRoot(unittest.TestCase):
    def assert_refused(self, config, line=None, *, args=()):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            attachment = base / "sample.txt"
            attachment.write_text("test", encoding="utf-8")
            result, queued = queue(base, config, "--attachment", str(attachment), *args)
            self.assertEqual(result.returncode, 1)
            self.assertEqual(queued, [])
            self.assertFalse(any(p.is_dir() for p in base.iterdir()))
            self.assertEqual(result.stdout, "")
            self.assertNotIn(str(base), result.stderr)
            self.assertNotIn("PRIVATE", result.stderr)
            self.assertNotIn("Traceback", result.stderr)
            self.assertIn("--relay-root", result.stderr)
            if line is None:
                self.assertIn("relay_root_not_configured", result.stderr)
            else:
                self.assertRegex(result.stderr, rf"\bline {line}\b")
            return result.stderr

    def test_document_and_blocks_outside_the_chain(self):
        config = """# header\tcomment

--- # only document
0.a/b-c_d:
- one
- - two
  - three
- key: value
  other:
    - nested: [a, {b: 'c # d'}] # comment
- io:
    providers:
      kakao:
        relay_root: PRIVATE
_map: {a: b, c: [one, two]}
""" + CONFIG + "after:\n  ignored: plain#text # comment\n"
        for text in (config, config.replace("\n", "\r\n")):
            with self.subTest(text=text), tempfile.TemporaryDirectory() as tmp:
                result, queued = queue(Path(tmp).resolve(), text)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(queued, ["relay/outbox/pending"])

    def test_text_is_preserved(self):
        for value, folder in [
            ('"12"', "12"), ("'null'", "null"), ("Project 'A'", "Project 'A'"),
            ("자료/중계", "자료/중계"), ("'  relay  '", "  relay  "),
            ('" relay "', " relay "),
            ("2026-reports", "2026-reports"), ("2026-12-31 reports", "2026-12-31 reports"),
        ]:
            with self.subTest(value=value), tempfile.TemporaryDirectory() as tmp:
                result, queued = queue(Path(tmp).resolve(), PREFIX + " " + value)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(queued, [f"{folder}/outbox/pending"])

    def test_missing_file(self):
        error = self.assert_refused(None)
        self.assertIn("workspace.config.yaml was not found under --work", error)

    def assert_read_error(self, base, work):
        # Use the platform's own wording without the filename.
        with self.assertRaises(OSError) as failure:
            (work / "workspace.config.yaml").read_bytes()
        cause = failure.exception.strerror
        self.assertTrue(cause)
        result, queued = queue(base, None, work=work)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(queued, [])
        self.assertEqual(result.stdout, "")
        self.assertNotIn(str(base), result.stderr)
        self.assertNotIn("Traceback", result.stderr)
        self.assertEqual(
            result.stderr, f"Cannot read workspace.config.yaml: {cause}. Check --work or use --relay-root.\n"
        )

    def test_file_as_work(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            work = base / "file.txt"
            work.touch()
            self.assert_read_error(base, work)

    def test_config_is_directory(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            (base / "workspace.config.yaml").mkdir()
            self.assert_read_error(base, base)

    def test_empty_override(self):
        for value in ("", " ", " \t "):
            with self.subTest(value=value):
                error = self.assert_refused(CONFIG, args=("--relay-root", value))
                self.assertIn("--relay-root is empty", error)

    def test_format_characters(self):
        self.assert_refused(BOM_UTF8 + CONFIG.encode(), 1)
        self.assert_refused(CONFIG.encode() + b"# PRIVATE" + BOM_UTF8, 5)
        # The emoji contains a zero-width joiner.
        self.assert_refused(CONFIG + "# PRIVATE 👩‍💻\n", 5)

    def test_missing_or_empty(self):
        for config in ["", "# only\n", "other: relay\n", PREFIX, PREFIX + " # PRIVATE",
                       PREFIX + " ''", PREFIX + " ' '", PREFIX + ' " "',
                       "io:\n  providers:\n    other:\n      relay_root: PRIVATE\n"]:
            with self.subTest(config=config):
                error = self.assert_refused(config)
                self.assertIn("set io.providers.kakao.relay_root or use --relay-root", error)

    def test_non_text_and_unsupported_root_values(self):
        for value in [
            "null", "NuLL", "yes", "OFF", "True", "false", "12", "-3", "0xA", "+1.5",
            ".inf", ".NaN", "1:23", "1:02:03.5", "2026-12-31", "2026-12-31T11:00:00Z",
            "2026-1-2  9:10:00 -05:00", "0b101", "0o755", "1.3e-4", "1_000",
            "[]", "{root: PRIVATE}", "[a, b]", "&r PRIVATE", "*r", "!!str PRIVATE",
            "|", ">-", r'"PRIVATE\nroot"', "'it''s PRIVATE'", r"'PRIVATE\root'",
            '"PRIVATE" extra', "PRIVATE: value", "PRIVATE:", "%PRIVATE",
            "'PRIVATE\n        folder'", '"PRIVATE\n        folder"',
        ]:
            with self.subTest(value=value):
                self.assert_refused(PREFIX + " " + value + "\n", 4)

    def test_null_tilde_never_expands_to_a_home(self):
        # Check the resolver directly so a regression cannot write to a home folder.
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            (base / "workspace.config.yaml").write_text(PREFIX + " ~\n", encoding="utf-8")
            resolve = runpy.run_path(str(SCRIPT))["resolve_relay_root"]
            with self.assertRaisesRegex(SystemExit, r"line 4.*--relay-root"):
                resolve(base, None)

    def test_validate_the_whole_file(self):
        for extra in [
            "bad: |", "bad: &name PRIVATE", "bad: *name", "bad: !tag PRIVATE",
            "bad: 'PRIVATE", 'bad: "PRIVATE', "bad: [PRIVATE", "bad: {PRIVATE",
            "bad: [PRIVATE}", "bad: [PRIVATE] tail", "bad: [PRIVATE # ]",
            "bad: [:PRIVATE]", "bad: {key: :PRIVATE}", "bad: [PRIVATE?key]",
            "bad: [!!str PRIVATE]", 'bad: {"quoted": PRIVATE}', "bad: [a, 'it''s']",
            "bad : PRIVATE", "기타: PRIVATE", "'key': PRIVATE", "bad:\tPRIVATE",
            "bad: PRIVATE\rhidden", "bad: PRIVATE\vhidden", "...", "--- # PRIVATE",
        ]:
            with self.subTest(extra=extra):
                self.assert_refused(CONFIG + extra + "\n", 5)
        self.assert_refused(CONFIG.encode() + b"# PRIVATE" + "한".encode()[:1], 5)

    def test_hidden_keys_and_wrong_columns(self):
        for prefix in ["|", ">", "'PRIVATE", '"PRIVATE', "[PRIVATE,", "{key: PRIVATE,"]:
            with self.subTest(prefix=prefix):
                self.assert_refused("io:\n  providers:\n    kakao:\n      text: " + prefix
                                    + "\n        relay_root: PRIVATE\n      relay_root: relay\n", 4)
        for config, line in [
            ("'io':\n", 1), ('io:\n  "providers":\n', 2), (PREFIX.replace("relay_root", "'relay_root'"), 4),
            ("io: {providers: {kakao: {relay_root: PRIVATE}}}", 1),
            ("io:\n  providers: []", 2), ("io:\n  providers:\n    kakao: PRIVATE", 3),
            ("io:\n- providers: PRIVATE", 2), (PREFIX + "\n      - PRIVATE", 5),
            (PREFIX + "\n        folder: PRIVATE", 5), (PREFIX + "\n        PRIVATE", 5),
            (CONFIG + "        PRIVATE\n", 5), (CONFIG + "   bad: PRIVATE\n", 5),
            (PREFIX.replace("kakao:", "kakao:\n    기타:") + " PRIVATE", 4),
            (PREFIX.replace("kakao:", "kakao:\n    sandbox :") + " PRIVATE", 4),
            ("---\n---\n" + CONFIG, 2), ("- item\n" + CONFIG, 2),
        ]:
            with self.subTest(config=config):
                self.assert_refused(config, line)

    def test_duplicate_keys_only_on_the_chain(self):
        for depth, key in enumerate(("io", "providers", "kakao", "relay_root")):
            with self.subTest(key=key):
                self.assert_refused(CONFIG + "  " * depth + key + ": # PRIVATE\n", 5)
        with tempfile.TemporaryDirectory() as tmp:
            text = "other:\n  io:\n    relay_root: PRIVATE\n" + CONFIG
            result, queued = queue(Path(tmp).resolve(), text)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(queued, ["relay/outbox/pending"])

    def test_override_bypasses_even_an_undecodable_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            result, queued = queue(Path(tmp).resolve(), "한".encode()[:1], "--relay-root", " manual ")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(queued, [" manual /outbox/pending"])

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
