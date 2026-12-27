#!/bin/sh
""":"
exec /usr/bin/python3 -I -S "$0" "$@"
":"""
# Operator-bound adapter. The achan caller owns policy, consent and persistence.
import base64
import hashlib
import http.client
import json
import os
import re
import secrets
import stat
import sys
from email.message import EmailMessage
from email.policy import SMTP
from urllib.parse import quote

LIMIT = 1024 * 1024
ROUTES = {
    ("gws", "gmail.send"): "mail",
    ("gws", "gmail.draft"): "mail",
    ("mso", "mail.send"): "mail",
    ("mso", "mail.draft"): "mail",
    ("mso", "teams.chat.send"): "text",
    ("telegram", "message.send"): "text",
    ("telegram", "bot.notify"): "notification",
}


def require(condition):
    if not condition:
        raise ValueError("invalid transport data")


def decode(data):
    def unique(pairs):
        obj = dict(pairs)
        require(len(obj) == len(pairs))
        return obj
    return json.loads(data.decode("utf-8"), object_pairs_hook=unique, parse_constant=lambda _: require(False))


def safe(value):
    return isinstance(value, str) and value and value.strip() == value and value.isprintable()


def credential(provider, account):
    # Never interpret an account string as a path. Pin each directory as we go.
    home = os.environ["HOME"]
    require(home.startswith("/") and ".." not in home.split("/") and home != "/")
    directory = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    parent = os.open("/", directory)
    try:
        home_parts = home.strip("/").split("/")
        for i, part in enumerate(home_parts + [".config", "achan", "provider-send", provider], start=1):
            child = os.open(part, directory, dir_fd=parent)
            os.close(parent)
            parent = child
            if i >= len(home_parts):
                meta = os.fstat(parent)
                require(meta.st_uid == os.geteuid() and not meta.st_mode & 0o022)
        require(not meta.st_mode & 0o077)
        name = hashlib.sha256(account.encode()).hexdigest() + ".json"
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        with os.fdopen(fd, "rb") as file:
            meta = os.fstat(fd)
            require(stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1 and
                    meta.st_uid == os.geteuid() and not meta.st_mode & 0o077)
            raw = file.read(16385)
            require(len(raw) <= 16384)
    finally:
        os.close(parent)
    profile = decode(raw)
    require(set(profile) == {"account", "token"} and profile["account"] == account)
    token = profile["token"]
    if provider == "telegram":
        require(re.fullmatch(r"[1-9][0-9]*:[A-Za-z0-9_-]+", token) and token.split(":")[0] == account)
    else:
        require(re.fullmatch(r"[A-Za-z0-9._~+/-]+=*", token))
    return token


def read_request(stream):
    line = stream.readline(LIMIT + 2)
    require(line.endswith(b"\n") and len(line) <= LIMIT + 1)
    q = decode(line)
    require(set(q) == {"schema", "provider", "account", "operation", "operation_id",
                       "fingerprint", "adapter", "recipients", "cc", "body", "external", "attachments"})
    require(q["schema"] == "achan-transport/v1" and safe(q["operation_id"]) and
            re.fullmatch("sha256:[0-9a-f]{64}", q["fingerprint"]) and safe(q["account"]))
    require(ROUTES[q["provider"], q["operation"]] == q["adapter"])
    opts = q["external"]
    require(set(opts) == {"subject", "bcc", "silent", "disable_link_preview"})
    require(type(opts["silent"]) is bool and type(opts["disable_link_preview"]) is bool)
    require(q["body"].strip() and "\0" not in q["body"] and q["recipients"])
    groups = [q["recipients"], q["cc"], opts["bcc"]]
    require(all(isinstance(group, list) and len(group) <= 100 for group in groups))
    targets = [v for group in groups for v in group]
    require(all(safe(v) for v in targets) and len({v.lower() for v in targets}) == len(targets))
    if q["adapter"] == "mail":
        require(safe(opts["subject"]) and "=?" not in opts["subject"])
        for address in targets + [q["account"]]:
            require(re.fullmatch(r"[A-Za-z0-9_+-]+(?:\.[A-Za-z0-9_+-]+)*@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+", address))
    else:
        require(len(targets) == 1 and opts["subject"] is None)
    if q["provider"] != "telegram":
        require(not opts["silent"] and not opts["disable_link_preview"])
        if q["adapter"] == "text":
            require(not q["attachments"] and re.fullmatch(r"[A-Za-z0-9_:@.-]+", targets[0])
                    and targets[0] not in (".", ".."))
    else:
        require(re.fullmatch(r"[1-9][0-9]*", q["account"]))
        require(re.fullmatch(r"-?[1-9][0-9]*", targets[0]) and len(q["attachments"]) <= 1)
        require(len(q["body"]) <= (1024 if q["attachments"] else 4096))
        require(not q["attachments"] or not opts["disable_link_preview"])
    files = {}
    budget = 64 * LIMIT
    require(isinstance(q["attachments"], list) and len(q["attachments"]) <= 16)
    for file in q["attachments"]:
        require(set(file) == {"name", "size", "sha256"})
        name, size = file["name"], file["size"]
        require(safe(name) and not name.startswith(".") and not set('/\\"').intersection(name))
        require(name not in files and type(size) is int and 0 < size <= budget)
        content = stream.read(size)
        require(len(content) == size and "sha256:" + hashlib.sha256(content).hexdigest() == file["sha256"])
        files[name] = content
        budget -= size
    require(not stream.read(1))
    return q, files


def gmail(q, files):
    mail = EmailMessage(policy=SMTP)
    mail["From"] = q["account"]
    for field, group in [("To", q["recipients"]), ("Cc", q["cc"]), ("Bcc", q["external"]["bcc"])]:
        if group:
            mail[field] = ", ".join(group)
    mail["Subject"] = q["external"]["subject"]
    mail.set_content(q["body"])
    for name, data in files.items():
        mail.add_attachment(data, maintype="application", subtype="octet-stream", filename=name)
    message = {"raw": base64.urlsafe_b64encode(mail.as_bytes()).decode("ascii")}
    user = "/gmail/v1/users/" + quote(q["account"], safe="")
    if q["operation"] == "gmail.draft":
        return user + "/drafts", {"message": message}
    return user + "/messages/send", message


def graph(q, files):
    message = {"body": {"contentType": "text", "content": q["body"]}}
    if q["operation"] == "teams.chat.send":
        return "/v1.0/chats/" + quote(q["recipients"][0], safe="") + "/messages", message
    message["subject"] = q["external"]["subject"]
    for field, group in [("to", q["recipients"]), ("cc", q["cc"]), ("bcc", q["external"]["bcc"])]:
        message[field + "Recipients"] = [{"emailAddress": {"address": item}} for item in group]
    if files:
        message["attachments"] = [
            {"@odata.type": "#microsoft.graph.fileAttachment", "name": name,
             "contentBytes": base64.b64encode(data).decode("ascii")} for name, data in files.items()
        ]
    user = "/v1.0/users/" + quote(q["account"], safe="")
    if q["operation"] == "mail.draft":
        return user + "/messages", message
    return user + "/sendMail", {"message": message}


def telegram(q, files):
    opts = q["external"]
    data = {"chat_id": q["recipients"][0], "disable_notification": opts["silent"]}
    if not files:
        data.update(text=q["body"], link_preview_options={"is_disabled": opts["disable_link_preview"]})
        return "/sendMessage", data, "application/json"
    boundary = secrets.token_hex(24)
    data.update(caption=q["body"], disable_notification=json.dumps(opts["silent"]))
    fields = [f'--{boundary}\r\nContent-Disposition: form-data; name="{key}"\r\n\r\n{value}\r\n'
              for key, value in data.items()]
    name, content = next(iter(files.items()))
    fields.append(f'--{boundary}\r\nContent-Disposition: form-data; name="document"; '
                  f'filename="{name}"\r\nContent-Type: application/octet-stream\r\n\r\n')
    body = "".join(fields).encode() + content + f"\r\n--{boundary}--\r\n".encode()
    return "/sendDocument", body, "multipart/form-data; boundary=" + boundary


def verdict(q, status, raw):
    # A submission acknowledgement is never proof of recipient delivery.
    if q["operation"] == "mail.send" and status == 202 and not raw:
        return "submitted"
    reply = decode(raw)
    if status in (400, 401, 403, 404, 413, 422, 429):
        if q["provider"] == "telegram":
            require(reply["ok"] is False and reply["error_code"] == status and "result" not in reply)
        else:
            require(isinstance(reply["error"], dict) and "code" in reply["error"] and "id" not in reply)
        return "rejected"
    require("error" not in reply and "error_code" not in reply)
    if q["provider"] == "telegram":
        item = reply["result"]
        require(status == 200 and reply["ok"] is True and type(item["message_id"]) is int
                and item["message_id"] > 0 and str(item["chat"]["id"]) == q["recipients"][0])
    else:
        require(status == (200 if q["provider"] == "gws" else 201) and safe(reply["id"]))
        require(q["operation"] != "mail.send")
        if q["operation"] == "teams.chat.send":
            require(reply["chatId"] == q["recipients"][0])
        if q["operation"] == "mail.draft":
            require(reply["isDraft"] is True)
    return "submitted"


def submit(q, files):
    provider = q["provider"]
    token = credential(provider, q["account"])
    headers = {"Content-Type": "application/json"}
    if provider == "telegram":
        host = "api.telegram.org"
        route, data, headers["Content-Type"] = telegram(q, files)
        route = "/bot" + token + route
    else:
        host = "gmail.googleapis.com" if provider == "gws" else "graph.microsoft.com"
        route, data = (gmail if provider == "gws" else graph)(q, files)
        headers["Authorization"] = "Bearer " + token
    body = data if isinstance(data, bytes) else json.dumps(data).encode()
    conn = http.client.HTTPSConnection(host, timeout=15)
    try:
        conn.request("POST", route, body=body, headers=headers)
        response = conn.getresponse()
        raw = response.read(LIMIT + 1)
        require(len(raw) <= LIMIT and response.length in (None, 0))
        return verdict(q, response.status, raw)
    finally:
        conn.close()


def main():
    try:
        require(sys.argv[1:] == ["--achan-transport-v1"])
        q, files = read_request(sys.stdin.buffer)
    except Exception:
        return 2
    try:
        status = submit(q, files)
    except Exception:
        status = "unknown"
    print(json.dumps({"schema": "achan-provider-result/v1", "operation_id": q["operation_id"],
                      "fingerprint": q["fingerprint"], "status": status}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
