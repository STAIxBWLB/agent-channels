#!/usr/bin/env python3
"""kakao_send.py — enqueue a KakaoTalk send request onto the relay bus.

Writes a kakao-send/v1 request file into <relay_root>/outbox/pending/ so the
dedicated-Mac relay (agent-kakao-relay) sends it. This script never
touches KakaoTalk; it only writes one file (plus an optional
attachment copy) into the synced folder.

The relay sends text only. It fails any request that carries an attachment
and does not send that request's text either.

Usage:
  kakao_send.py --work <workRoot> --chat "<room name>" --text "message" \
      [--attachment /path/to/file] [--relay-root <override>]

Exit codes: 0 queued, 1 configuration, missing attachment file or queue
write error, 2 invalid arguments.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import sys
import tempfile
import unicodedata
import uuid
from datetime import datetime, timezone
from pathlib import Path

SCHEMA = "kakao-send/v1"

_CHAIN = ("io", "providers", "kakao", "relay_root")
_NAME = r"[A-Za-z0-9_][A-Za-z0-9_./-]*"
_KEY = re.compile(f"({_NAME}):(?= |$)")
_FLOW_KEY = re.compile(_NAME + r":(?= |,|]|})")
_QUOTED = re.compile(r"""(?:"[^"\\]*"|'[^'\\]*')""")
# A path that looks like a YAML boolean, number, null or timestamp needs quotes.
_NON_TEXT = re.compile(
    r"~|null|true|false|yes|no|on|off|y|n|"
    r"[-+]?(?:\.(?:inf|nan)|0b[01_]+|0o[0-7_]+|0x[0-9a-f_]+|"
    r"(?:[0-9][0-9_]*(?::[0-9]+)*(?:\.[0-9_]*)?|\.[0-9][0-9_]*)(?:e[-+]?[0-9]+)?)|"
    r"[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}"
    r"(?:(?:t| +)[0-9]{1,2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]*)?(?: *(?:z|[-+][0-9]{1,2}(?::[0-9]{2})?))?)?",
    re.IGNORECASE | re.ASCII,
)


def _refuse(line: int) -> None:
    raise SystemExit(f"unsupported_workspace_config: line {line}. Specify --relay-root.")


def _plain(value: str, line: int) -> None:
    if (not value or value[0] in ",[]{}#&*!|>'\"%@`" or value in ("=", "<<")
            or re.match(r"[-?:]( |$)", value) or ": " in value or value.endswith(":")):
        _refuse(line)


def _flow(value: str, line: int) -> None:
    """Validate a one-line collection outside the lookup path, without decoding it."""
    def spaces(pos):
        while pos < len(value) and value[pos] == " ":
            pos += 1
        return pos

    def collection(pos):
        end = "]" if value[pos] == "[" else "}"
        pos = spaces(pos + 1)
        while pos < len(value) and value[pos] != end:
            key = _FLOW_KEY.match(value, pos)
            if key:
                pos = spaces(key.end())
            elif end == "}":
                _refuse(line)
            if pos == len(value):
                _refuse(line)
            if value[pos] in "[{":
                pos = collection(pos)
            elif value[pos] in "\"'":
                quoted = _QUOTED.match(value, pos)
                if not quoted:
                    _refuse(line)
                pos = quoted.end()
            elif not key or value[pos] not in (",", end):
                start = pos
                while pos < len(value) and value[pos] not in "[]{},":
                    pos += 1
                word = value[start:pos].rstrip(" ")
                # Flow syntax also treats '?' and a leading ':' as indicators.
                if " #" in word or "?" in word or word.startswith(":"):
                    _refuse(line)
                _plain(word, line)
            pos = spaces(pos)
            if pos < len(value) and value[pos] == ",":
                pos = spaces(pos + 1)
            else:
                break
        if pos == len(value) or value[pos] != end:
            _refuse(line)
        return pos + 1

    try:
        tail = value[collection(0):]
    except RecursionError:
        _refuse(line)
    if not re.fullmatch(r" *| +#.*", tail):
        _refuse(line)


def _scalar(value: str, line: int, *, root: bool = False) -> str | None:
    if value[0] in "\"'":
        quoted = _QUOTED.match(value)
        if not quoted or not re.fullmatch(r" *| +#.*", value[quoted.end():]):
            _refuse(line)
        return quoted.group()[1:-1]
    if value[0] in "[{":
        if root:
            _refuse(line)
        _flow(value, line)
        return None
    word = value.partition(" #")[0].rstrip(" ")
    _plain(word, line)
    if root and _NON_TEXT.fullmatch(word):
        _refuse(line)
    return word


def _relay_root(text: str) -> str | None:
    """Validate the entire document. A later line can still change an earlier value."""
    # Each block remembers its column and current key. None marks a sequence.
    blocks: list[tuple[int, str | None]] = []
    can_nest = True
    started = False
    seen = set()
    found = None
    for number, raw in enumerate(text.replace("\r\n", "\n").split("\n"), 1):
        line = raw.strip(" ")
        if any(c != "\t" and unicodedata.category(c) in ("Cc", "Zl", "Zp", "Cf") for c in raw):
            _refuse(number)
        if not line or line.startswith("#"):
            continue
        if "\t" in line:
            _refuse(number)
        if not started and re.fullmatch(r"---(?: +#.*| *)", raw):
            started = True
            continue
        started = True
        column = len(raw) - len(raw.lstrip(" "))
        while blocks and blocks[-1][0] > column:
            blocks.pop()
            can_nest = False

        # A compact list can open several blocks on one line, as in "- - key: value".
        after_dash = False
        while True:
            match = _KEY.match(line)
            dash = line == "-" or line.startswith("- ")
            if not match and not dash:
                if not after_dash:
                    _refuse(number)
                _scalar(line, number)
                can_nest = False
                break

            # An indentless sequence ends when its parent's next key appears.
            if match and blocks and blocks[-1] == (column, None):
                blocks.pop()
                can_nest = False
            if blocks and blocks[-1][0] == column and (blocks[-1][1] is None) == dash:
                blocks.pop()
            elif not can_nest:
                _refuse(number)

            key = match.group(1) if match else None
            depth = len(blocks)
            on_path = depth <= len(_CHAIN) and all(k == _CHAIN[i] for i, (_, k) in enumerate(blocks))
            if on_path and (depth == len(_CHAIN) or (depth and dash)):
                _refuse(number)
            on_path = on_path and key == _CHAIN[depth]
            if on_path:
                if key in seen:
                    _refuse(number)
                seen.add(key)
            blocks.append((column, key))
            value = line[1 if dash else match.end():].lstrip(" ")
            can_nest = not value or value.startswith("#")
            if can_nest:
                break
            if dash:
                column += len(line) - len(value)
                line = value
                after_dash = True
                can_nest = True
                continue
            if on_path and key != "relay_root":
                _refuse(number)
            result = _scalar(value, number, root=on_path)
            if on_path:
                found = result
            break
    return found


def resolve_relay_root(work: Path, override: str | None) -> Path:
    if override is not None:
        if not override.strip():
            raise SystemExit("relay_root_not_configured: --relay-root is empty. Specify a folder path.")
        value = override
    else:
        try:
            data = (work / "workspace.config.yaml").read_bytes()
        except FileNotFoundError:
            raise SystemExit(
                "relay_root_not_configured: workspace.config.yaml was not found under --work. "
                "Check --work or use --relay-root."
            ) from None
        except OSError as error:
            raise SystemExit(
                f"Cannot read workspace.config.yaml: {error.strerror}. Check --work or use --relay-root."
            ) from None
        try:
            text = data.decode("utf-8")
        except UnicodeDecodeError as error:
            _refuse(data.count(b"\n", 0, error.start) + 1)
        value = _relay_root(text)
        if value is None or not value.strip():
            raise SystemExit("relay_root_not_configured: set io.providers.kakao.relay_root or use --relay-root.")
    return Path(os.path.expanduser(value))


def sanitize(name: str) -> str:
    return re.sub(r"[^A-Za-z0-9._-]", "-", name)


def main() -> int:
    parser = argparse.ArgumentParser(description="Enqueue a kakao-send/v1 request.")
    parser.add_argument("--work", required=True, help="workspace root containing workspace.config.yaml")
    parser.add_argument("--chat", required=True, help="exact KakaoTalk room display name")
    parser.add_argument("--text", default="", help="plain text message")
    parser.add_argument("--attachment", default=None, help="file to copy to the bus; the relay refuses requests with one")
    parser.add_argument("--relay-root", default=None, help="override relay bus root")
    parser.add_argument("--requested-by", default="io-kakao-skill")
    args = parser.parse_args()

    if not args.text and not args.attachment:
        parser.error("text or attachment is required")

    relay_root = resolve_relay_root(Path(args.work), args.relay_root)
    request_id = str(uuid.uuid4())

    attachment_field = None
    if args.attachment:
        source = Path(args.attachment)
        if not source.is_file():
            raise SystemExit(f"attachment_not_found: {source}")
        target_dir = relay_root / "outbox" / "attachments"
        target_dir.mkdir(parents=True, exist_ok=True)
        target_name = f"{request_id}-{sanitize(source.name)}"
        shutil.copy2(source, target_dir / target_name)
        attachment_field = f"outbox/attachments/{target_name}"

    payload = {
        "schema": SCHEMA,
        "id": request_id,
        "chat": args.chat,
        "text": args.text,
        "attachment": attachment_field,
        "requested_by": args.requested_by,
        "requested_at": datetime.now(timezone.utc).isoformat(),
    }

    pending = relay_root / "outbox" / "pending"
    pending.mkdir(parents=True, exist_ok=True)
    # Atomic write: temp file in the same directory, then rename. The tmp
    # name must NOT end in .json — the relay's pending filter matches *.json.
    fd, tmp_name = tempfile.mkstemp(dir=pending, prefix=".tmp-", suffix=".part")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, ensure_ascii=False, indent=2)
            handle.write("\n")
        os.replace(tmp_name, pending / f"{request_id}.json")
    except OSError as exc:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise SystemExit(f"enqueue_failed: {exc}")

    print(json.dumps({"id": request_id, "path": str(pending / f"{request_id}.json")}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
