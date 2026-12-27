#!/usr/bin/env python3
"""Offline request/response tests for the operator's pinned outbound adapter."""
import base64
import hashlib
import io
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from email import message_from_bytes
from email.policy import default
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "adapters/provider-send.sh"
ADAPTER = runpy.run_path(str(SCRIPT))
FILE = b"synthetic file"


def frame(q, raw=b""):
    return json.dumps(q).encode() + b"\n" + raw


def request(operation, attachment=False):
    route = next(pair for pair in ADAPTER["ROUTES"] if pair[1] == operation)
    provider = route[0]
    mail = ADAPTER["ROUTES"][route] == "mail"
    target = "target@example.invalid" if mail else "-999" if provider == "telegram" else "19:test@thread.v2"
    return {
        "schema": "achan-transport/v1", "provider": provider, "account": "99" if provider == "telegram" else "mail@example.invalid",
        "operation": operation, "operation_id": "synthetic", "fingerprint": "sha256:" + "a" * 64,
        "adapter": ADAPTER["ROUTES"][route], "body": "합성 본문", "recipients": [target],
        "cc": ["cc@example.invalid"] if mail else [],
        "attachments": [{"name": "공유.pdf", "size": len(FILE), "sha256": "sha256:" + hashlib.sha256(FILE).hexdigest()}] if attachment else [],
        "external": {"subject": "합성 제목" if mail else None, "bcc": ["blind@example.invalid"] if mail else [],
                     "silent": provider == "telegram", "disable_link_preview": provider == "telegram" and not attachment},
    }


class Adapter(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        for mock in [patch.dict(os.environ, HOME=str(self.home)), patch("socket.getaddrinfo", side_effect=AssertionError),
                     patch("http.client.HTTPSConnection")]:
            self.http = mock.start()
            self.addCleanup(mock.stop)
        self.client = self.http.return_value
        self.response = self.client.getresponse.return_value
        self.response.length = 0

    def profile(self, q):
        folder = self.home / ".config" / "achan" / "provider-send" / q["provider"]
        folder.mkdir(mode=0o700, parents=True, exist_ok=True)
        path = folder / (hashlib.sha256(q["account"].encode()).hexdigest() + ".json")
        path.write_text(json.dumps({"account": q["account"], "token": "99:mock" if q["provider"] == "telegram" else "mock"}))
        path.chmod(0o600)
        return path

    def invoke(self, payload):
        stdout, stderr = io.StringIO(), io.StringIO()
        with patch.object(sys, "argv", [str(SCRIPT), "--achan-transport-v1"]), \
             patch.object(sys, "stdin", io.TextIOWrapper(io.BytesIO(payload))), \
             patch.object(sys, "stdout", stdout), patch.object(sys, "stderr", stderr):
            code = ADAPTER["main"]()
        self.assertEqual(stderr.getvalue(), "")
        if code != 0:
            self.assertEqual(stdout.getvalue(), "")
            return None
        value = json.loads(stdout.getvalue())
        self.assertEqual(value, {"schema": "achan-provider-result/v1", "operation_id": "synthetic",
                                 "fingerprint": "sha256:" + "a" * 64, "status": value["status"]})
        return value["status"]

    def check_call(self, op, code, reply, *, file=False):
        self.http.reset_mock()
        q = request(op, file)
        self.profile(q)
        self.response.status = code
        self.response.read.return_value = b"" if reply is None else json.dumps(reply).encode()
        self.assertEqual(self.invoke(frame(q, FILE if file else b"")), "submitted")
        self.client.request.assert_called_once()
        self.client.close.assert_called_once()
        call = self.client.request.call_args
        self.assertEqual(call.args[0], "POST")
        return call.args[1], call.kwargs["body"], call.kwargs["headers"]

    def test_mail(self):
        for draft in [True, False]:
            route, body, headers = self.check_call("gmail.draft" if draft else "gmail.send", 200, {"id": "mock"}, file=True)
            self.assertEqual(headers["Authorization"], "Bearer mock")
            self.assertTrue(route.endswith("/drafts" if draft else "/messages/send"))
            data = json.loads(body)
            raw = (data["message"] if draft else data)["raw"]
            parsed = message_from_bytes(base64.urlsafe_b64decode(raw), policy=default)
            self.assertEqual(parsed["Subject"], "합성 제목")
            for field, name in [("To", "target"), ("Cc", "cc"), ("Bcc", "blind")]:
                self.assertEqual(parsed[field], name + "@example.invalid")
            self.assertEqual(next(parsed.iter_attachments()).get_payload(decode=True), FILE)

            route, body, _ = (self.check_call("mail.draft", 201, {"id": "mock", "isDraft": True}, file=True)
                              if draft else self.check_call("mail.send", 202, None, file=True))
            self.assertTrue(route.endswith("/messages" if draft else "/sendMail"))
            data = json.loads(body)
            message = data if draft else data["message"]
            self.assertEqual(message["bccRecipients"][0]["emailAddress"]["address"], "blind@example.invalid")
            self.assertEqual(base64.b64decode(message["attachments"][0]["contentBytes"]), FILE)

    def test_chats_and_document(self):
        route, body, _ = self.check_call("teams.chat.send", 201, {"id": "mock", "chatId": "19:test@thread.v2"})
        self.assertIn("/chats/", route)
        self.assertEqual(json.loads(body)["body"], {"contentType": "text", "content": "합성 본문"})
        result = {"ok": True, "result": {"message_id": 1, "chat": {"id": -999}}}
        route, body, _ = self.check_call("bot.notify", 200, result)
        self.assertTrue(route.endswith("/sendMessage"))
        data = json.loads(body)
        self.assertTrue(data["disable_notification"] and data["link_preview_options"]["is_disabled"])
        route, body, headers = self.check_call("message.send", 200, result, file=True)
        self.assertTrue(route.endswith("/sendDocument"))
        self.assertIn("multipart/form-data", headers["Content-Type"])
        self.assertIn(FILE, body)
        self.assertIn("공유.pdf".encode(), body)

    def test_ambiguous_or_interrupted_replies_stay_unknown(self):
        q = request("message.send")
        self.profile(q)
        for code, raw, length in [(307, b"", 0), (503, b"", 0), (200, b'{"ok":true}', 0),
                                  (200, b'{"ok":true,"result":{"message_id":1,"chat":{"id":23}}}', 0),
                                  (200, b'{"ok":true,"result":{"message_id":1,"chat":{"id":-999}}}', 1),
                                  (200, b'{"ok":false,"ok":true}', 0), (200, b"x" * (1024 * 1024 + 1), 0)]:
            self.client.reset_mock()
            self.response.status, self.response.length = code, length
            self.response.read.return_value = raw
            self.assertEqual(self.invoke(frame(q)), "unknown")
            self.client.request.assert_called_once()
        self.response.status = 403
        self.response.read.return_value = b'{"ok":false,"error_code":403}'
        self.assertEqual(self.invoke(frame(q)), "rejected")
        self.client.request.side_effect = TimeoutError("SYNTHETIC_SECRET")
        self.assertEqual(self.invoke(frame(q)), "unknown")

    def test_unexpected_mail_and_chat_results(self):
        for op, code, reply in [
            ("mail.send", 202, {"error": "ambiguous"}),
            ("mail.send", 201, {"id": "draft"}),
            ("mail.draft", 201, {"id": "draft", "isDraft": False}),
            ("teams.chat.send", 201, {"id": "test", "chatId": "other"}),
            ("gmail.send", 200, {"id": "mock", "error": {"code": 400}}),
            ("gmail.draft", 200, {}),
        ]:
            self.response.status = code
            self.response.read.return_value = json.dumps(reply).encode()
            q = request(op)
            self.profile(q)
            self.assertEqual(self.invoke(frame(q)), "unknown")

    def test_invalid_inputs_and_credentials_never_launch(self):
        q = request("mail.send", True)
        mail = self.profile(q)
        for payload in [
            frame(q, FILE[:-1]), frame(q, FILE + b"x"), frame(q, b"x" * len(FILE)),
            frame({**q, "recipients": ["a@example.invalid,extra@example.invalid"]}, FILE),
            frame({**q, "external": {**q["external"], "subject": "bad\nBcc: fake"}}, FILE),
            frame({**q, "attachments": [{**q["attachments"][0], "name": "../x.pdf"}]}, FILE),
            frame({**q, "operation": "other"}, FILE), frame({**q, "endpoint": "other"}, FILE),
            frame({**request("message.send"), "body": "x" * 4097}),
            frame({**request("message.send"), "recipients": ["alias"]}),
            frame({**request("bot.notify"), "account": "0"}),
            frame({**request("teams.chat.send"), "recipients": ["../else"]}),
        ]:
            self.assertIsNone(self.invoke(payload))
        mail.chmod(0o644)
        self.assertEqual(self.invoke(frame(q, FILE)), "unknown")
        mail.chmod(0o600)
        target = mail.rename(mail.with_suffix(".other"))
        mail.symlink_to(target)
        self.assertEqual(self.invoke(frame(q, FILE)), "unknown")
        self.http.assert_not_called()

    def test_profile_cannot_select_a_different_sender(self):
        q = request("bot.notify")
        path = self.profile(q)
        for profile in [{"account": "other", "token": "99:mock"}, {"account": "99", "token": "66:mock"},
                        {"account": "99", "token": "99:mock/other"}]:
            path.write_text(json.dumps(profile))
            self.assertEqual(self.invoke(frame(q)), "unknown")
        path.parent.chmod(0o755)
        path.write_text(json.dumps({"account": "99", "token": "99:mock"}))
        self.assertEqual(self.invoke(frame(q)), "unknown")
        self.http.assert_not_called()

    def test_pinned_executable_rejects_wrong_flag(self):
        result = subprocess.run([str(SCRIPT)], input=b"invalid", capture_output=True, env={"HOME": str(self.home)})
        self.assertEqual((result.returncode, result.stdout, result.stderr), (2, b"", b""))


if __name__ == "__main__":
    unittest.main()
