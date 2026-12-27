#!/usr/bin/env python3
"""Offline tests of the Telegram session helpers with the real Telethon.

Only the sender is replaced. It records each request and answers from synthetic data.
"""
import asyncio
import contextlib
import datetime
import io
import json
import os
from pathlib import Path
import socket
import sys
import tempfile
import unittest
from unittest import mock

from telethon import errors, functions, sessions, types
from telethon.crypto import AuthKey

SKILLS = Path(__file__).resolve().parents[1] / "skills"
sys.path.insert(0, str(Path(os.environ.get("ACHAN_SKILLS_DIR", SKILLS)).resolve() / "achan-fetch/scripts"))
import auth  # noqa: E402
import telegram_monitor  # noqa: E402

DATE = datetime.datetime(2026, 1, 2, tzinfo=datetime.timezone.utc)


def user(number, **kw):
    return types.User(id=number, access_hash=number + 1, first_name="Fixture", **kw)


def group(number):
    return types.Chat(id=number, title="group", photo=types.ChatPhotoEmpty(), participants_count=2, date=DATE, version=1)


def channel(number):
    return types.Channel(id=number, title="channel", photo=types.ChatPhotoEmpty(), date=DATE, access_hash=number + 2)


def community(number):
    return types.Community(id=number, title="community", photo=types.ChatPhotoEmpty(), date=DATE, access_hash=number + 3)


OWNER = user(9, is_self=True)
LARGE = user(1099511627775)  # the last ID of a user
DIRECT = channel(2500000000000)  # in the range of the direct messages of channels
CHATS = {"user": [OWNER, user(10), LARGE], "group": [group(9)], "channel": [channel(9), DIRECT, community(11)]}
CLOSED = [types.ChatForbidden(12, "closed"), types.ChannelForbidden(13, 14, "closed"), types.CommunityForbidden(14, 15, "closed")]


class Sender:
    """Stands in for the connection to Telegram."""
    requests: list = []
    signed_in = True
    failures: dict = {}  # by the name of the request, each raised once

    def __init__(self, auth_key, **_):
        self.auth_key = AuthKey(bytes(range(256)))
        self.open = False

    async def connect(self, connection):
        self.open = True
        return True

    async def disconnect(self):
        self.open = False

    def is_connected(self):
        return self.open

    def _transport_connected(self):
        return self.open

    @property
    def disconnected(self):
        return asyncio.get_running_loop().create_future()

    def send(self, request, ordered=False):
        updates = True
        while hasattr(request, "query"):
            updates = updates and not isinstance(request, functions.InvokeWithoutUpdatesRequest)
            request = request.query
        name = type(request).__name__
        self.requests.append((name, updates))
        future = asyncio.get_running_loop().create_future()
        if name in self.failures:
            future.set_exception(self.failures.pop(name))
        else:
            try:
                future.set_result(self.answer(request))
            except errors.RPCError as exc:
                future.set_exception(exc)
        return future

    def answer(self, request):
        known = {kind: {chat.id: chat for chat in chats} for kind, chats in CHATS.items()}
        if isinstance(request, (functions.help.GetConfigRequest, functions.auth.SendCodeRequest)):
            return types.auth.SentCode(types.auth.SentCodeTypeApp(5), "PRIVATE_HASH")
        if isinstance(request, functions.auth.SignInRequest):
            Sender.signed_in = True
            return types.auth.Authorization(OWNER)
        if not self.signed_in:
            raise errors.AuthKeyUnregisteredError(request)
        if isinstance(request, functions.users.GetUsersRequest):
            return [OWNER if isinstance(one, types.InputUserSelf) else known["user"][one.user_id] for one in request.id]
        if isinstance(request, functions.messages.GetChatsRequest):
            return types.messages.Chats([known["group"][number] for number in request.id])
        if isinstance(request, functions.channels.GetChannelsRequest):
            return types.messages.Chats([known["channel"][one.channel_id] for one in request.id])
        if isinstance(request, functions.messages.GetHistoryRequest):
            peer = request.peer
            peer = (types.PeerUser(OWNER.id) if isinstance(peer, types.InputPeerSelf) else
                    types.PeerUser(peer.user_id) if isinstance(peer, types.InputPeerUser) else
                    types.PeerChat(peer.chat_id) if isinstance(peer, types.InputPeerChat) else types.PeerChannel(peer.channel_id))
            author = types.PeerUser(10) if isinstance(peer, types.PeerChat) else None
            message = types.Message(id=1, peer_id=peer, from_id=author, date=DATE, message="text", post=isinstance(peer, types.PeerChannel))
            return types.messages.Messages([message], [], CHATS["group"] + CHATS["channel"], CHATS["user"])
        if isinstance(request, functions.messages.GetDialogsRequest):
            open_chats = CHATS["group"] + CHATS["channel"]
            peers = [types.PeerChat(one.id) if isinstance(one, (types.Chat, types.ChatForbidden)) else types.PeerChannel(one.id)
                     for one in CLOSED + open_chats] + [types.PeerUser(one.id) for one in CHATS["user"]]
            dialogs = [types.Dialog(peer, 1, 0, 0, 0, 0, 0, 0, types.PeerNotifySettings()) for peer in peers]
            return types.messages.Dialogs(dialogs, [], CLOSED + open_chats, CHATS["user"])
        if isinstance(request, functions.updates.GetStateRequest):
            return types.updates.State(pts=5, qts=0, date=DATE, seq=1, unread_count=0)
        if isinstance(request, functions.updates.GetDifferenceRequest):
            return types.updates.DifferenceEmpty(DATE, 1)
        raise AssertionError(f"no answer for {type(request).__name__}")


class Library(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.file = Path(tmp.name).resolve() / "fixture.session"
        Sender.requests, Sender.signed_in, Sender.failures = [], True, {}
        for patch in (mock.patch("telethon.client.telegrambaseclient.MTProtoSender", Sender),
                      mock.patch.object(socket.socket, "connect", side_effect=AssertionError("network")),
                      mock.patch.dict(os.environ, TELEGRAM_API_ID="4242", TELEGRAM_API_HASH="PRIVATE_HASH")):
            patch.start()
            self.addCleanup(patch.stop)

    def store(self, *users, chats=()):
        session = sessions.SQLiteSession(str(self.file))
        session.process_entities(types.contacts.ResolvedPeer(None, list(users), list(chats)))
        session.save()
        session.close()

    def run_main(self, module, *args):
        out, err = io.StringIO(), io.StringIO()
        argv = ["helper", "--session-file", str(self.file), *args]
        with mock.patch.object(sys, "argv", argv), contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = module.main()
        return code, out.getvalue(), err.getvalue()

    def scan(self, *chats):
        args = [part for chat in chats for part in ("--chat", chat)]
        code, out, err = self.run_main(telegram_monitor, "--output-json", *args)
        self.assertEqual((code, err), (0, ""))
        result = json.loads(out)
        self.assertEqual(result["skippedDialogs"], 0 if chats else len(CLOSED))
        return [message["peerId"] for message in result["messages"]]

    def assert_no_updates(self):
        self.assertTrue(Sender.requests)
        self.assertEqual([one for one in Sender.requests if one[1] or "State" in one[0] or "Difference" in one[0]], [])

    def test_a_scan_asks_for_no_updates(self):
        self.store(user(10), chats=[group(9), channel(9)])
        peers = ["10", "-9", "-1000000000009"]
        self.assertEqual(self.scan(*peers), peers)
        self.assert_no_updates()
        self.assertEqual({name for name, _ in Sender.requests}, {
            "GetConfigRequest", "GetUsersRequest", "GetChatsRequest", "GetChannelsRequest", "GetHistoryRequest"})

    def test_a_session_that_is_not_signed_in_asks_for_no_updates(self):
        Sender.signed_in = False
        code, out, err = self.run_main(telegram_monitor, "--chat", "10")
        self.assertEqual((code, out, err.split(":")[0]), (2, "", "auth_required"))
        self.assert_no_updates()

    def test_a_login_asks_for_no_updates_and_leaves_a_usable_session(self):
        Sender.signed_in = False
        with mock.patch("builtins.input", side_effect=["+15550100", "12345"]):
            code, out, err = self.run_main(auth)
        self.assertEqual((code, out.splitlines()[-1], err), (0, "Telegram session ready", ""))
        self.assertIn("SignInRequest", [name for name, _ in Sender.requests])
        self.assert_no_updates()
        self.assertEqual(self.scan("9"), ["9"])

    def test_the_owner_is_restored_next_to_a_chat_with_the_same_number(self):
        for chats in ([group(9)], [channel(9)], [group(9), channel(9)]):
            for users in ([OWNER], []):  # without its row, the owner is asked for again
                with self.subTest(chats=len(chats), kind=type(chats[0]).__name__, users=len(users)):
                    self.file.unlink(missing_ok=True)
                    self.store(types.InputPeerUser(0, OWNER.id), user(10), *users, chats=chats)
                    restored = []
                    client = "telethon._updates.EntityCache.set_self_user"
                    with mock.patch(client, autospec=True, side_effect=lambda cache, *who: restored.append(who)):
                        self.assertEqual(self.scan("10"), ["10"])
                    self.assertEqual({(number, access) for number, _, access in restored}, {(OWNER.id, OWNER.access_hash)})

    def test_a_short_wait_is_reported_and_not_slept_through(self):
        self.store(user(10))
        for name in ("GetUsersRequest", "GetHistoryRequest"):
            Sender.requests, Sender.failures = [], {name: errors.FloodWaitError(None, capture=1)}
            code, out, err = self.run_main(telegram_monitor, "--chat", "10")
            self.assertEqual((code, out), (1, ""))
            self.assertRegex(err, r"\Arate_limited: [^\n]+ \(1 seconds\)\n\Z")
            self.assertEqual(Sender.requests[-1][0], name)  # and nothing after it

    def test_a_frozen_account_is_named(self):
        self.store(user(10))
        for error in (errors.FrozenParticipantMissingError, errors.FrozenMethodInvalidError):
            Sender.failures = {"GetHistoryRequest": error(None)}
            code, _, err = self.run_main(telegram_monitor, "--chat", "10")
            self.assertEqual((code, err.split(":")[0]), (1, "account_restricted"))

    def test_each_type_of_open_chat_is_read(self):
        found = self.scan()  # the recent dialogs, with the closed ones first
        self.assertEqual(found, ["-9", "-1000000000009", "-3500000000000", "-1000000000011", "9", "10", str(LARGE.id)])
        self.assert_no_updates()
        for peer in found:  # the session file holds each now
            self.assertEqual(self.scan(peer), [peer])

    def test_large_ids_are_read(self):
        self.store(LARGE, chats=[DIRECT])
        peers = [str(LARGE.id), "-3500000000000"]
        self.assertEqual(self.scan(*peers), peers)


if __name__ == "__main__":
    unittest.main()
