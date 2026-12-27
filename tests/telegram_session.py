#!/usr/bin/env python3
"""Offline tests of the Telegram session helpers with a fake client."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

# `skills.rs` checks that an export has the same bytes. Set the variable to test one.
SKILLS = Path(__file__).resolve().parents[1] / "skills"
SCRIPTS = Path(os.environ.get("ACHAN_SKILLS_DIR", SKILLS)).resolve() / "achan-fetch/scripts"

# Always comes first on the path, so that an installed Telethon is never reached.
# Leaves a mark when a client is made. `FAIL` names the step that raises, and what.
FAKE = '''
import asyncio, builtins, datetime, logging, os, pathlib
from types import SimpleNamespace
try:
    import sqlite3
except ImportError:  # the real one goes on too, with a session in memory
    sqlite3 = None

if os.environ.get("FAIL") == "import":
    raise ImportError("PRIVATE_ERROR")

class RPCError(Exception): pass
class FloodError(RPCError): pass
class FloodWaitError(FloodError): seconds = 77
class FloodPremiumWaitError(FloodError): seconds = 77
class ServerError(RPCError): pass
class TimedOutError(RPCError): pass
RpcTimeout = type("TimeoutError", (TimedOutError,), {})  # its name is the same as Python's own
class UnauthorizedError(RPCError): pass
class AuthKeyUnregisteredError(UnauthorizedError): pass
class ForbiddenError(RPCError): pass
class BadRequestError(RPCError): pass
class ChannelPrivateError(BadRequestError): pass
class PhoneNumberFloodError(BadRequestError): pass
class FrozenParticipantMissingError(BadRequestError): pass
class FrozenMethodInvalidError(FloodError): pass
class AuthKeyError(RPCError): pass
class PhonePasswordFloodError(AuthKeyError): pass
class UpdateAppToLoginError(AuthKeyError): pass

def step(name):
    with open(os.environ["MARK"], "a") as log:
        print(name, file=log)
    where, _, kind = os.environ.get("FAIL", "").partition(":")
    if where != name:
        return
    logging.getLogger("telethon").error("PRIVATE_LOG")
    if kind == "interrupt":
        raise KeyboardInterrupt("PRIVATE_ERROR")
    if kind == "cancel":
        raise asyncio.CancelledError("PRIVATE_ERROR")
    raise (globals().get(kind) or getattr(sqlite3, kind, None) or getattr(builtins, kind))("PRIVATE_ERROR")

KINDS = ["User", "Chat", "Channel", "Community", "UserEmpty", "ChatEmpty", "ChatForbidden", "ChannelForbidden", "CommunityForbidden"]
types = SimpleNamespace(**{name: type(name, (SimpleNamespace,), {}) for name in KINDS})

def split(marked):
    if marked > 0:
        return "User", marked
    return ("Channel", -marked - 1000000000000) if marked < -1000000000000 else ("Chat", -marked)

def chat(marked, title, username=None, more=(), kind=None):
    return getattr(types, kind or split(marked)[0])(
        id=split(marked)[1], title=title, username=username, marked=marked,
        usernames=[SimpleNamespace(username=name, active=name != "Sold") for name in more] or None)

# A user, a group and a channel share the number 9. A title can look like any other form.
KNOWN = {c.marked: c for c in [
    chat(9, "Fixture chat", "Fixture_User"), chat(-9, "group"), chat(-1000000000009, "channel", None, ["first", "Second", "Sold"]),
    chat(31, "8"), chat(32, "@second"), chat(33, "+1 555 0100"), chat(34, "https://t.me/first")]}
GROUPS = [chat(-9, "group"), chat(-1000000000009, "channel"), chat(9, "Fixture chat")] + [
    chat(-100 - i, f"Chat {i}") for i in range(17)]
KNOWN.update((c.marked, c) for c in GROUPS if c.marked not in KNOWN)
CLOSED = [chat(41, "", kind="UserEmpty"), chat(-41, "", kind="ChatEmpty"),
          chat(-42, "closed", kind="ChatForbidden"), chat(-1000000000041, "closed", kind="ChannelForbidden")]
KNOWN.update((c.marked, c) for c in CLOSED)
# The account left the one, and the other moved to a supergroup. Their history can still be open.
KNOWN[-1000000000043], KNOWN[-43] = chat(-1000000000043, "left"), chat(-43, "moved")
KNOWN[-1000000000043].left = KNOWN[-43].deactivated = True
# The last user but one, and the direct messages of a channel.
KNOWN[1099511627774], KNOWN[-3500000000000] = chat(1099511627774, "large"), chat(-3500000000000, "direct")
KNOWN[35] = KNOWN[9]  # an answer for another chat than the one asked for
HANDLES = {"@fixture_user": KNOWN[9], "@second": KNOWN[-1000000000009], "@renamed": KNOWN[9], "@sold": KNOWN[-1000000000009], "@private_chat": chat(77, "", "PRIVATE_CHAT")}

def resolve_id(marked):
    kind, number = split(marked)
    return number, lambda number: SimpleNamespace(kind=kind, number=number)

class SQLiteSession:
    def __init__(self, session_id):
        assert session_id.endswith(".session")
        step("open")
    async def get_input_entity(self, peer):
        marked = {"User": peer.number, "Chat": -peer.number, "Channel": -1000000000000 - peer.number}[peer.kind]
        if marked not in KNOWN and peer.kind != "Chat":  # the real one passes any group number on
            raise ValueError("PRIVATE_ERROR")
        return SimpleNamespace(marked=marked)

sessions = SimpleNamespace(SQLiteSession=SQLiteSession)

async def maybe_async(value): return await value

utils = SimpleNamespace(get_peer_id=lambda chat: chat.marked, resolve_id=resolve_id, maybe_async=maybe_async)

def dialog(entity):
    return SimpleNamespace(id=entity.marked, name=entity.title, entity=entity)

class Message:
    def __init__(self, id):
        self.id, self.message, self.date = id, f"text {id}", datetime.datetime(2026, 1, 2)
    async def get_sender(self):
        step("sender")
        return SimpleNamespace(first_name="Fixture", last_name="Sender")

class TelegramClient:
    def __init__(self, session, api_id, api_hash, *, receive_updates, flood_sleep_threshold, raise_last_call_error):
        assert (api_id, api_hash) == (4242, "PRIVATE_HASH")
        assert (receive_updates, flood_sleep_threshold) == (False, 0)
        self.keep_error = raise_last_call_error
        self.session = session
    async def connect(self): step("connect")
    async def disconnect(self):
        step("disconnect")
        if os.environ.get("CLOSE") == "fails":
            raise OSError("PRIVATE_ERROR")
        if os.environ.get("CLOSE") == "cancel":
            raise asyncio.CancelledError("PRIVATE_ERROR")
    async def is_user_authorized(self): raise AssertionError("asks for updates")
    if os.environ.get("FAIL") != "library":
        async def _on_login(self, user): raise AssertionError("asks for updates")
    async def start(self): step("start")
    async def get_me(self): return None if os.environ.get("FAIL") == "authorized" else SimpleNamespace(username="PRIVATE_NAME")
    async def get_entity(self, name):
        try:
            step("entity")
        except (FloodError, ServerError, TimedOutError):
            if self.keep_error:
                raise
            raise ValueError("PRIVATE_ERROR")
        if not isinstance(name, str):
            return KNOWN[name.marked]
        assert name.startswith("@"), "Telethon guesses"
        return HANDLES[name.lower()]
    async def get_dialogs(self, limit):
        step("dialogs")
        return [dialog(entity) for entity in [*(CLOSED if "CLOSED_FIRST" in os.environ else []), *GROUPS][:limit]]
    async def iter_messages(self, chat, limit):
        step("messages")
        for i in range(min(limit, 30)):
            yield Message(i)
'''


class Session(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="PRIVATE_PATH")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.assertNotIn(os.pathsep, str(self.root), "The fake module needs a path without this character")
        (self.root / "lib").mkdir()
        (self.root / "lib/telethon.py").write_text(FAKE)
        self.mark = self.root / "client"
        self.session = self.root / "sessions/PRIVATE.session"

    def run_script(self, name, *args, session=None, **env):
        keys = dict(TELEGRAM_API_ID="4242", TELEGRAM_API_HASH="PRIVATE_HASH")
        env = {**keys, **env, "PYTHONPATH": str(self.root / "lib"), "MARK": str(self.mark)}
        return subprocess.run(
            [sys.executable, "-B", SCRIPTS / name, "--session-file", str(session or self.session), *args],
            cwd=self.root, capture_output=True, text=True, timeout=30, env=env)

    def refused(self, kind, name, *args, code=1, client=True, **kw):
        result = self.run_script(name, *args, **kw)
        self.assertEqual(result.returncode, code, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertNotIn("PRIVATE", result.stderr)
        self.assertNotIn("Traceback", result.stderr)
        # One line with the class, the cause and the next step.
        self.assertRegex(result.stderr, rf"\A{kind}: [A-Z][^\n]+\. [A-Z][^\n]+\n\Z")
        self.assertEqual((self.mark.exists(), self.session.parent.exists()), (client, client))
        return result.stderr

    def steps(self):
        return self.mark.read_text().split() if self.mark.exists() else []

    def scan(self, *args, skipped=0, **env):
        self.mark.unlink(missing_ok=True)
        result = self.run_script("telegram_monitor.py", "--once", "--output-json", *args, **env)
        self.assertEqual((result.returncode, result.stderr), (0, ""))
        output = json.loads(result.stdout)
        self.assertEqual(output["skippedDialogs"], skipped)
        return output["messages"]

    def test_a_limit_below_one_stops_before_any_access(self):
        for limit in ("0", "-1"):
            for chat in ([], ["--chat", "PRIVATE_CHAT"]):
                for keys in ({}, dict(TELEGRAM_API_ID="", TELEGRAM_API_HASH="")):
                    self.refused("limit_invalid", "telegram_monitor.py", "--limit", limit, *chat,
                                 "--config-file", "PRIVATE_CONFIG", code=2, client=False, **keys)

    def test_total_and_per_chat_limits_and_the_output(self):
        self.assertEqual(self.scan("--chat", "@fixture_user", "--limit", "1"), [{
            "id": "9:0", "chatId": "9", "peerId": "9", "chatTitle": "Fixture chat", "sender": "Fixture Sender",
            "text": "text 0", "date": "2026-01-02T00:00:00", "permalink": None}])
        for args, count in [(["--chat", "9"], 20), (["--chat", "9", "--chat", "-9"], 40),
                            (["--chat", "9", "--chat", "-9", "--limit", "25"], 25), ([], 50),
                            (["--limit", "3"], 3), (["--limit", "1000"], 400)]:
            self.assertEqual(len(self.scan(*args)), count, args)
        quiet = self.run_script("telegram_monitor.py", "--once")
        self.assertEqual((quiet.returncode, quiet.stdout, quiet.stderr), (0, "", ""))

    def test_only_the_named_chats_are_read_and_each_once(self):
        channel = "-1000000000009"
        for chats, titles in [
            (["9", "@fixture_user", "@Fixture_User", "9"], ["Fixture chat"]),
            ([channel, "-9", "9", "@second"], ["channel", "group", "Fixture chat"]),
            (["-1000000000043", "-43"], ["left", "moved"]),
            (["1099511627774", "-3500000000000"], ["large", "direct"]),
            (["@second"], ["channel"]),  # a further username, and the title of another chat
        ]:
            found = self.scan(*[part for chat in chats for part in ("--chat", chat)], "--limit", "100")
            self.assertEqual([message["chatTitle"] for message in found], [t for t in titles for _ in range(20)])
            self.assertNotIn("dialogs", self.steps())
        found = self.scan("--limit", "60")  # the first three dialogs share the number 9
        self.assertEqual({(message["chatId"], message["peerId"]) for message in found},
                         {("9", "9"), ("9", "-9"), ("9", channel)})
        for peer in {message["peerId"] for message in found}:  # the output selects the same chat again
            self.assertEqual({message["peerId"] for message in self.scan("--chat", peer)}, {peer})

    def test_dialogs_closed_to_the_account_are_skipped_at_each_limit(self):
        for limit, skipped, titles in [("1", 1, set()), ("4", 4, set()), ("5", 4, {"group"}), ("30", 4, {"group", "channel"})]:
            found = self.scan("--limit", limit, skipped=skipped, CLOSED_FIRST="1")
            self.assertEqual({message["chatTitle"] for message in found}, titles)

    def test_a_session_path_through_a_link_is_refused_before_a_write(self):
        target = self.root / "PRIVATE_TARGET"
        folder, file, plain = (self.root / name for name in ("folder", "file.session", "plain.session"))
        folder.symlink_to(target)
        file.symlink_to(target / "x.session")
        plain.symlink_to(target / "x.session")
        for exists in (False, True):  # a link to nothing first
            if exists:
                target.mkdir()
            for path in (folder / "x.session", folder / "new/x.session", file, self.root / "plain"):
                for name in ("telegram_monitor.py", "auth.py"):
                    self.refused("session_path_invalid", name, session=path, code=2, client=False)
            self.assertEqual(target.exists() and list(target.iterdir()), [] if exists else False)

    def test_no_chat_is_read_when_one_is_refused(self):
        for chat in ("8", "-8", "-1000000000008", "35", "@renamed", "@sold"):
            self.mark.unlink(missing_ok=True)
            self.refused("chat_unavailable", "telegram_monitor.py", "--chat", "9", "--chat", chat, code=2)
            self.assertTrue({"messages", "dialogs"}.isdisjoint(self.steps()), chat)
        # Closed to the account, then the last number of each range. The limit ends the scan at the first chat.
        for chat in ("41", "-41", "-42", "-1000000000041", "1099511627775", "-999999999999", "-1000000000001",
                     "-1997852516352", "-2002147483649", "-4000000000000"):
            self.mark.unlink(missing_ok=True)
            self.refused("chat_unavailable", "telegram_monitor.py", "--limit", "1", "--chat", "9", "--chat", chat, code=2)
            self.assertTrue({"messages", "dialogs"}.isdisjoint(self.steps()), chat)
        self.mark.unlink()
        self.session.parent.rmdir()
        for chat in ("Fixture chat", "fixture_user", "group", "+1 555 0100", "+9", "(9)", " 9 ", "09", "0", "9" * 19, "1099511627776",
                     "-1000000000000", "-1997852516353", "-2002147483648", "-4000000000001", "1555010000000", "٩", "",
                     "@", "@-9", "@me", "@a__b", "@first\n", "https://t.me/first", "t.me/first", "me", "PRIVATE_CHAT"):
            self.refused("chat_invalid", "telegram_monitor.py", "--chat", "9", "--chat", chat, code=2, client=False)

    def test_a_provider_failure_shows_its_class_and_no_content(self):
        for fail, kind in [
            ("open:OperationalError", "session_unavailable"),
            ("connect:ConnectionError", "connection_failed"),
            ("connect:ConnectionResetError", "connection_failed"),
            ("connect:TimeoutError", "connection_failed"),
            ("messages:cancel", "connection_failed"),
            ("disconnect:ConnectionError", "connection_failed"),
            ("entity:ServerError", "provider_unavailable"),
            ("entity:TimedOutError", "provider_unavailable"),
            ("entity:RpcTimeout", "provider_unavailable"),
            ("entity:BadRequestError", "request_rejected"),
            ("entity:FrozenParticipantMissingError", "account_restricted"),
            ("messages:FrozenMethodInvalidError", "account_restricted"),
            ("entity:FloodPremiumWaitError", "rate_limited"),
            ("messages:FloodWaitError", "rate_limited"),
            ("messages:AuthKeyUnregisteredError", "auth_required"),
            ("messages:ForbiddenError", "access_denied"),
            ("messages:ChannelPrivateError", "access_denied"),
            ("sender:RPCError", "telegram_failed"),
            ("sender:RuntimeError", "telegram_failed"),
        ]:
            text = self.refused(kind, "telegram_monitor.py", "--chat", "@PRIVATE_CHAT", FAIL=fail)
            self.assertEqual("77 seconds" in text, kind == "rate_limited")
        for fail, kind in [("entity:ValueError", "chat_unavailable"), ("authorized", "auth_required")]:
            self.refused(kind, "telegram_monitor.py", "--chat", "@PRIVATE_CHAT", code=2, FAIL=fail)
        self.refused("connection_failed", "telegram_monitor.py", FAIL="dialogs:ConnectionError")
        for name, where in (("telegram_monitor.py", "messages"), ("auth.py", "start")):
            # A failure to close the session does not hide the first cause.
            for close in ("", "fails", "cancel"):
                self.refused("interrupted", name, code=130, FAIL=f"{where}:interrupt", CLOSE=close)
                self.refused("rate_limited", name, FAIL=f"{where}:FloodWaitError", CLOSE=close)

    def test_settings_are_checked_before_a_client_is_made(self):
        config = self.root / "PRIVATE.yaml"
        flags = ["--config-file", str(config)]
        empty = dict(TELEGRAM_API_ID="", TELEGRAM_API_HASH="")
        for name in ("telegram_monitor.py", "auth.py"):
            def check(kind, *args, **kw):
                self.refused(kind, name, *args, code=2, client=False, **kw)

            check("session_path_invalid", session="PRIVATE.session")
            check("credentials_missing", **empty)
            for number in ("PRIVATE_ID", "0", "-1", "2147483648"):
                check("credentials_invalid", TELEGRAM_API_ID=number)
            check("config_missing", "--config-file", "PRIVATE_CONFIG")
            check("arguments_invalid", "--PRIVATE_OPTION")
            config.write_bytes(b"telegram: PRIVATE \xff\n")
            check("config_unreadable", *flags)
            check("runtime_missing", FAIL="import")
            check("runtime_unsupported", FAIL="library")
        broken = self.root / "lib/sqlite3.py"
        broken.write_text("raise ImportError('PRIVATE_ERROR')")
        for name in ("telegram_monitor.py", "auth.py"):
            self.refused("runtime_missing", name, code=2, client=False)
        broken.unlink()
        self.refused("arguments_invalid", "telegram_monitor.py", "--limit", "PRIVATE", code=2, client=False)
        self.session.parent.write_text("")
        for name in ("telegram_monitor.py", "auth.py"):
            result = self.run_script(name)
            self.assertRegex(result.stderr, r"\Asession_unavailable: [^\n]+\n\Z")
            self.assertNotIn("PRIVATE", result.stderr)
        self.session.parent.unlink()
        config.write_text("telegram:\n  api_id: 4242\n  api_hash: PRIVATE_HASH\n")
        result = self.run_script("telegram_monitor.py", *flags, **empty)
        self.assertEqual((result.returncode, result.stderr), (0, ""))

    def test_login_names_neither_the_account_nor_the_error(self):
        result = self.run_script("auth.py")
        self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "Telegram session ready\n", ""))
        safe = self.run_script("auth.py", PYTHONSAFEPATH="1")
        self.assertEqual((safe.returncode, safe.stderr), (0, ""))
        for fail, kind in [("start:RuntimeError", "telegram_auth_failed"), ("start:cancel", "connection_failed"),
                           ("disconnect:OSError", "telegram_auth_failed"), ("start:FloodWaitError", "rate_limited"),
                           ("start:BadRequestError", "request_rejected"), ("start:AuthKeyError", "auth_required"),
                           ("start:PhonePasswordFloodError", "rate_limited"),
                           ("start:PhoneNumberFloodError", "rate_limited"),
                           ("start:UpdateAppToLoginError", "client_outdated")]:
            self.refused(kind, "auth.py", FAIL=fail)
        # Nothing failed before it, so a cancelled close is the failure.
        self.refused("connection_failed", "auth.py", CLOSE="cancel")


if __name__ == "__main__":
    unittest.main()
