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
import uuid
from datetime import datetime, timezone
from pathlib import Path

SCHEMA = "kakao-send/v1"


def _section_chain_value(text: str, chain: list[str], key: str) -> str | None:
    """Indentation-aware scan for a nested YAML value (e.g. io.providers.kakao.relay_root).

    Only a plain `key:` line, maybe with a comment, opens a section. Any other
    line hides the deeper lines below it, so block text, list items and quoted
    keys cannot pass for the wanted key. A section that starts with anything but
    a key is hidden as a whole, and an open quote or bracket hides the lines up
    to its end. A value stands complete on the line of
    its key; a null, an anchor, a tag, block text or a backslash in double quotes
    counts as not configured.
    """
    path: list[tuple[int, str]] = []  # (indent, section) stack
    hidden: int | None = None  # lines deeper than this belong to an earlier line
    found: str | None = None
    opened = False  # the line before opened a section
    closer = ""  # ends a quote or bracket that an earlier line left open
    for raw in text.split("\n"):
        stripped = raw.strip(" \t")
        if not stripped or stripped.startswith("#"):
            continue
        if closer:
            if closer in stripped:
                closer = ""
            continue
        depth = len(raw) - len(raw.lstrip(" "))
        if hidden is not None and depth > hidden:
            if found:
                return None  # the value goes on below its line
            continue
        if found:
            return found
        hidden = None
        while path and path[-1][0] >= depth:
            path.pop()
            opened = False
        first, opened = opened, False
        m = re.fullmatch(r"([A-Za-z0-9_-]+):(?:[ \t]+(.*))?", stripped)
        value = m.group(2) or "" if m else ""
        if m and (not value or value.startswith("#")):
            path.append((depth, m.group(1)))
            opened = True
            continue
        if first and (stripped[0] in "&*!|>[{-" or not re.search(r":(?:[ \t]|$)", stripped)):
            hidden = path[-1][0]  # the section holds text or a list, not keys
            continue
        hidden = depth
        # ponytail: finds the first closing character only; nested brackets need a YAML parser.
        end = {'"': '"', "'": "'", "[": "]", "{": "}"}.get(value[:1], "")
        if end not in value[1:]:
            closer = end
        if not m or m.group(1) != key or [section for _, section in path] != chain:
            continue
        # A " #" inside quotes is part of the value, not a comment.
        quoted = re.fullmatch(r"""(?:"([^"\\]*)"|'((?:[^']|'')*)')(?:[ \t]+#.*)?""", value)
        if quoted:
            found = quoted.group(1) or (quoted.group(2) or "").replace("''", "'")
        elif value[0] not in "\"'&*!|>[{%@`":
            value = re.split(r"[ \t]+#", value, maxsplit=1)[0]
            if value not in ("~", "null", "Null", "NULL"):
                found = value
    return found


def resolve_relay_root(work: Path, override: str | None) -> Path:
    if override:
        return Path(os.path.expanduser(override))
    config = work / "workspace.config.yaml"
    if not config.is_file():
        raise SystemExit(f"relay_root_not_configured: {config} not found")
    text = config.read_text(encoding="utf-8")
    value = _section_chain_value(text, ["io", "providers", "kakao"], "relay_root")
    if not value:
        raise SystemExit("relay_root_not_configured: io.providers.kakao.relay_root missing")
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
