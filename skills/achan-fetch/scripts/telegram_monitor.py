#!/usr/bin/env python3
"""Telegram reader for the io-telegram skill.

Default mode is JSON-only: no inbox/drop writes happen unless another wrapper
chooses to persist the returned messages. A failure prints one line to stderr:
a stable error class, the cause and the next step. Names, chat IDs, paths and the
provider's own error text stay out of it.
"""

from __future__ import annotations

import argparse
import asyncio
import contextlib
import json
import logging
import os
import re
import sys
from pathlib import Path
from typing import Any, AsyncIterator, Callable

# By class name, so that Telethon is not needed to report a failure. The first
# match wins. A subclass such as `AuthKeyUnregisteredError` counts as its base.
FAILURES = [
    ("FloodWaitError", "rate_limited: Telegram asked to wait. Hold further calls until then"),
    ("FloodPremiumWaitError", "rate_limited: Telegram asked to wait. Hold further calls until then"),
    ("PhonePasswordFloodError", "rate_limited: Telegram limits the sign-in attempts. Hold further attempts for now"),
    ("PhoneNumberFloodError", "rate_limited: Telegram limits the sign-in attempts. Hold further attempts for now"),
    ("UpdateAppToLoginError", "client_outdated: Telegram asks for a newer client. Ask the operator to update Telethon"),
    ("UnauthorizedError", "auth_required: Telegram does not accept the session. Have its owner sign in again"),
    ("AuthKeyError", "auth_required: Telegram does not accept the session. Have its owner sign in again"),
    ("ForbiddenError", "access_denied: Telegram denied access. Ask the chat's owner to check the membership"),
    ("ChannelPrivateError", "access_denied: Telegram denied access. Ask the chat's owner to check the membership"),
    ("FrozenParticipantMissingError", "account_restricted: Telegram froze this account. Ask its owner to check the account in Telegram"),
    ("FrozenMethodInvalidError", "account_restricted: Telegram froze this account. Ask its owner to check the account in Telegram"),
    ("BadRequestError", "request_rejected: Telegram rejected the request. Check the chat or the sign-in details"),
    ("ServerError", "provider_unavailable: Telegram has an internal fault. Wait, then try again"),
    ("TimedOutError", "provider_unavailable: Telegram has an internal fault. Wait, then try again"),
    ("ConnectionError", "connection_failed: Telegram is not reachable. Check the network, then try again"),
    ("TimeoutError", "connection_failed: Telegram did not answer in time. Check the network, then try again"),
    ("CancelledError", "connection_failed: The request ended without an answer. Check the network, then try again"),
    ("DatabaseError", "session_unavailable: The session file cannot be used. Close other programs that use it"),
]


# A peerId, or a username in the form that Telegram accepts.
CHAT = re.compile(r"-?[1-9][0-9]{0,12}|@[a-z](?:(?!__)[a-z0-9_]){1,30}[a-z0-9]", re.IGNORECASE | re.ASCII)
# From https://core.telegram.org/api/bots/ids: users, groups, channels, direct messages of channels.
PEER_IDS = [(1, 1099511627775), (-999999999999, -1), (-1997852516352, -1000000000001), (-4000000000000, -2002147483649)]


class Refusal(Exception):
    """A cause that this script found itself. The text is safe to print."""


class Parser(argparse.ArgumentParser):
    def error(self, message: str) -> None:  # type: ignore[override]
        # The original message repeats the rejected value.
        self.exit(2, "arguments_invalid: An option is unknown, missing or malformed. Run with --help\n")


def failure(exc: BaseException, fallback: str) -> str:
    names = [cls.__name__ for cls in type(exc).__mro__]
    for name, text in FAILURES:
        if name in names:
            seconds = getattr(exc, "seconds", None)
            return f"{text} ({seconds} seconds)" if isinstance(seconds, int) else text
    return f"{fallback}: Unexpected {'provider ' if 'RPCError' in names else ''}error. Stop and report this step"


def run(job: Callable[[], None], fallback: str) -> int:
    """Run `job` and return the exit code. No error text of a library gets out."""
    logging.disable(logging.CRITICAL)
    try:
        job()
    except Refusal as exc:
        print(exc, file=sys.stderr)
        return 2
    except KeyboardInterrupt:
        print("interrupted: Stopped before the end. Run it again", file=sys.stderr)
        return 130
    except (Exception, asyncio.CancelledError) as exc:  # noqa: BLE001 - CLI boundary
        print(failure(exc, fallback), file=sys.stderr)
        return 1
    return 0


def parse_args() -> argparse.Namespace:
    parser = Parser(description="Read recent Telegram messages")
    parser.add_argument("--once", action="store_true", help="Run one scan and exit")
    parser.add_argument("--output-json", action="store_true", help="Write normalized JSON to stdout")
    add_session_options(parser)
    parser.add_argument("--chat", action="append", default=[],
                        help="@username or peerId of an approved chat. Can be repeated. Without it, up to 20 recent dialogs are read")
    parser.add_argument("--limit", type=int, default=50, help="Most messages in total, at least 1")
    return parser.parse_args()


def add_session_options(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--session-file", required=True, help="Absolute Telethon session file path")
    parser.add_argument("--config-file", help="YAML config containing telegram.api_id/api_hash")
    parser.add_argument("--api-id", help="Default: TELEGRAM_API_ID, then the config file")
    parser.add_argument("--api-hash", help="Default: TELEGRAM_API_HASH, then the config file")


def open_client(args: argparse.Namespace) -> Any:
    session_file = Path(args.session_file).expanduser()
    if not session_file.is_absolute():
        raise Refusal("session_path_invalid: The session path is relative. Pass an absolute --session-file")
    api_id = args.api_id or os.environ.get("TELEGRAM_API_ID")
    api_hash = args.api_hash or os.environ.get("TELEGRAM_API_HASH")
    if args.config_file:
        config = read_config_credentials(Path(args.config_file).expanduser())
        api_id, api_hash = api_id or config[0], api_hash or config[1]
    if not api_id or not api_hash:
        raise Refusal("credentials_missing: No api_id or api_hash. Set TELEGRAM_API_ID and TELEGRAM_API_HASH")
    try:
        number = int(api_id)
    except ValueError:
        number = 0
    if not 0 < number < 2**31:
        raise Refusal("credentials_invalid: The api_id is not a valid number. Check TELEGRAM_API_ID")
    try:
        import sqlite3  # noqa: F401 - without it Telethon only warns, and keeps no session

        from telethon import TelegramClient, sessions
    except ImportError:
        raise Refusal(
            "runtime_missing: Telethon or SQLite is not installed for this Python. "
            "Run `askill env sync --apply` to build the shared environment"
        ) from None
    # ponytail: Client below replaces this private method of 1.46.0. Under a new name Telethon's own would run
    # again. Drop both when Telethon has an option for it.
    if not hasattr(TelegramClient, "_on_login"):
        raise Refusal("runtime_unsupported: This Telethon is not a tested version. Ask the operator to install 1.46.0")
    # Telethon adds the suffix to a name without it. The check has to see the final name.
    session_file = Path(str(session_file).removesuffix(".session") + ".session")
    try:
        # ponytail: a link made after this check is still followed. Open by descriptor if others can write here.
        if any(part.is_symlink() for part in (session_file, *session_file.parents)):
            raise Refusal("session_path_invalid: The session path goes through a link. Pass the real path")
        session_file.parent.mkdir(parents=True, exist_ok=True)
    except OSError:
        raise Refusal("session_unavailable: The session folder cannot be used. Check --session-file") from None

    class Session(sessions.SQLiteSession):
        def get_entity_rows_by_id(self, id: int, exact: bool = True) -> Any:
            # Not exact, a user's ID also finds the group or channel with the same number.
            # Telethon restores the account's owner that way.
            return super().get_entity_rows_by_id(id)

    class Client(TelegramClient):
        async def _on_login(self, user: Any) -> Any:
            # Runs at each connect and login. Telethon's own asks for what is new in the whole account.
            return user

        async def is_user_authorized(self) -> bool:  # Telethon's own asks for the state of the updates
            return await self.get_me() is not None

    return Client(
        Session(str(session_file)), number, api_hash,
        receive_updates=False,
        flood_sleep_threshold=0,  # report each wait, also a short one
        raise_last_call_error=True,  # otherwise a failure of the provider is a ValueError, like an unknown chat
    )


def read_config_credentials(path: Path) -> tuple[str | None, str | None]:
    if not path.is_file():
        raise Refusal("config_missing: The config file does not exist. Check --config-file")
    try:
        text = path.read_text(encoding="utf-8")
        try:
            import yaml  # type: ignore[import-untyped]
        except ImportError:
            return read_simple_yaml_credentials(text)
        data = yaml.safe_load(text) or {}
        telegram = data.get("telegram", data) if isinstance(data, dict) else {}
        return _string_value(telegram.get("api_id")), _string_value(telegram.get("api_hash"))
    except Exception:  # noqa: BLE001 - a parser error quotes the file
        raise Refusal("config_unreadable: The config file cannot be read as YAML. Check --config-file") from None


def read_simple_yaml_credentials(text: str) -> tuple[str | None, str | None]:
    values: dict[str, str] = {}
    in_telegram = False
    for line in text.splitlines():
        raw = line.split("#", 1)[0].rstrip()
        stripped = raw.strip()
        if not stripped:
            continue
        if stripped == "telegram:":
            in_telegram = True
            continue
        if in_telegram and not raw.startswith((" ", "\t")):
            in_telegram = False
        if in_telegram and ":" in stripped:
            key, value = stripped.split(":", 1)
            values[key.strip()] = value.strip().strip("'\"")
    return _string_value(values.get("api_id")), _string_value(values.get("api_hash"))


def _string_value(value: Any) -> str | None:
    if value is None:
        return None
    text = str(value).strip()
    return text or None


def message_to_dict(message: Any, chat: Any, sender: Any) -> dict[str, Any]:
    from telethon import utils

    sender_name = ""
    if sender is not None:
        first = getattr(sender, "first_name", "") or ""
        last = getattr(sender, "last_name", "") or ""
        username = getattr(sender, "username", "") or ""
        sender_name = " ".join(part for part in [first, last] if part).strip() or username
    chat_id = str(getattr(chat, "id", "") or "")
    chat_title = (
        getattr(chat, "title", None)
        or getattr(chat, "username", None)
        or getattr(chat, "first_name", None)
        or chat_id
    )
    return {
        "id": f"{chat_id}:{message.id}",
        "chatId": chat_id,  # a user, a group and a channel can share it
        "peerId": str(utils.get_peer_id(chat)),
        "chatTitle": str(chat_title or ""),
        "sender": sender_name,
        "text": message.message or "",
        "date": message.date.isoformat() if message.date else "",
        "permalink": None,
    }


@contextlib.asynccontextmanager
async def session(args: argparse.Namespace) -> AsyncIterator[Any]:
    """Close the client at the end. A failure to close does not hide an earlier one."""
    client = open_client(args)
    try:
        yield client
    except BaseException:
        with contextlib.suppress(Exception, asyncio.CancelledError):
            await client.disconnect()
        raise
    await client.disconnect()


def selects_a_chat(name: str) -> bool:
    if not CHAT.fullmatch(name):
        return False
    return name.startswith("@") or any(low <= int(name) <= high for low, high in PEER_IDS)


def is_open(chat: Any) -> bool:
    """Telegram answers for a chat that is closed to the account with a placeholder of another type and the same ID."""
    from telethon import types

    return isinstance(chat, (types.User, types.Chat, types.Channel, types.Community))


async def find_chats(client: Any, names: list[str]) -> list[Any]:
    """Return each chat once, in the order given.

    Telethon guesses what a string is: a phone number, a username or a title. So
    an ID is resolved here, with its type, from what the session file knows, and
    the chat found for a username has to carry it.
    """
    from telethon import utils

    chats: dict[int, Any] = {}  # by marked ID, which holds the type too
    for name in names:
        try:
            if name.startswith("@"):
                chat = await client.get_entity(name)
                more = [item.username for item in getattr(chat, "usernames", None) or [] if item.active]
                known = name[1:].lower() in [(handle or "").lower() for handle in (getattr(chat, "username", None), *more)]
            else:
                number, kind = utils.resolve_id(int(name))
                peer = await utils.maybe_async(client.session.get_input_entity(kind(number)))
                chat = await client.get_entity(peer)
                known = utils.get_peer_id(chat) == int(name)
        except (ValueError, KeyError):  # not in the session, or not in the answer
            known = False
        if not known or not is_open(chat):
            raise Refusal(
                "chat_unavailable: A chat is unknown or closed to this session. "
                "Ask the session's owner to check its @username or peerId"
            )
        chats.setdefault(utils.get_peer_id(chat), chat)
    return list(chats.values())


async def scan(args: argparse.Namespace) -> dict[str, Any]:
    async with session(args) as client:
        await client.connect()
        if not await client.is_user_authorized():
            raise Refusal("auth_required: Telegram session is not authorized. Have its owner sign in with auth.py")
        messages: list[dict[str, Any]] = []
        skipped = 0
        if args.chat:
            chats = await find_chats(client, args.chat)
        else:
            dialogs = await client.get_dialogs(limit=min(args.limit, 20))
            chats = [dialog.entity for dialog in dialogs if is_open(dialog.entity)]
            skipped = len(dialogs) - len(chats)
        result = {"messages": messages, "skippedDialogs": skipped}
        per_chat = max(1, min(args.limit, 20))
        for chat in chats:
            async for message in client.iter_messages(chat, limit=per_chat):
                if not getattr(message, "message", None):
                    continue
                sender = await message.get_sender()
                messages.append(message_to_dict(message, chat, sender))
                if len(messages) >= args.limit:
                    return result
        return result


def main() -> int:
    args = parse_args()

    def job() -> None:
        if args.limit < 1:
            raise Refusal("limit_invalid: The total limit is below 1. Pass a --limit of at least 1")
        if not all(selects_a_chat(name) for name in args.chat):
            raise Refusal("chat_invalid: A --chat is neither a peerId nor an @username. Ask the session's owner for one of them")
        result = asyncio.run(scan(args))
        if args.output_json:
            print(json.dumps(result, ensure_ascii=False))

    return run(job, "telegram_failed")


if __name__ == "__main__":
    raise SystemExit(main())
