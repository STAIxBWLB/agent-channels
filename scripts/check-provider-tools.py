#!/usr/bin/env python3
"""Probe only explicitly supplied, trusted local runtimes. No service calls."""
import argparse
import json
import os
from pathlib import Path
import re
import selectors
import signal
import subprocess
import sys
import tempfile
import time

LIMIT = 4096
TIMEOUT = 10
VERSION = r"[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}"
# -S keeps site hooks and executable .pth files out of this check. A venv
# before Python 3.14 then needs its site-packages directory supplied explicitly.
PYTHON_PROBE = """
import importlib.metadata as metadata
from pathlib import Path
import sys, sysconfig
base = Path(sys.argv[1])
if (base / 'pyvenv.cfg').is_file():
    sys.path.append(str(base / 'lib' / ('python%d.%d' % sys.version_info[:2]) / 'site-packages'))
else:
    sys.path.append(sysconfig.get_path('purelib'))
print('.'.join(map(str, sys.version_info[:3])))
for package in ('telethon', 'pyyaml'):
    try:
        print(metadata.version(package))
    except metadata.PackageNotFoundError:
        print('-')
"""


class Parser(argparse.ArgumentParser):
    def error(self, message):
        self.exit(2, "Specify trusted absolute tool paths. See --help.\n")


class Refused(Exception):
    pass


def executable(path):
    if not path or not path.is_absolute():
        raise Refused("absolute_path_required")
    if not path.exists():
        raise Refused("missing")
    if not path.is_file() or not os.access(path, os.X_OK):
        raise Refused("not_executable")
    return path


def command(name, path, node):
    path = executable(path)
    if name == "python":
        return [path, "-IBS", "-c", PYTHON_PROBE, path.parent.parent]
    if name == "ssh-keygen":
        return [path, "-?"]
    if name == "gws" and path.resolve(strict=True).name == "run.js":
        # The npm launcher can auto-install. Probe the existing binary only.
        inner = path.resolve(strict=True).parent / "bin/gws"
        if inner.resolve() != inner:
            raise Refused("unsafe_binary")
        path = executable(inner)
    if name in ("gws", "m365"):
        with path.open("rb") as source:
            first = source.readline(128).strip()
        if first.startswith(b"#!") and b"node" in first:
            if name == "gws":
                raise Refused("unsafe_binary")
            if not node:
                raise Refused("node_required")
            return [executable(node), path, "--version"]
    return [path, "--version"]


def output(args, keygen):
    if sys.platform == "darwin":
        args = ["/usr/bin/sandbox-exec", "-p", "(version 1)(allow default)(deny network*)", *args]
    with tempfile.TemporaryDirectory() as folder:
        home = str(Path(folder).resolve())
        env = dict(HOME=home, TMPDIR=home, PATH="/usr/bin:/bin", LC_ALL="C",
                   CI="true", NO_UPDATE_NOTIFIER="1", CLIMICROSOFT365_NO_TEL="1")
        child = subprocess.Popen(args, cwd=home, env=env, start_new_session=True,
                                 stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT if keygen else subprocess.DEVNULL)
        end = time.monotonic() + TIMEOUT
        with child, selectors.DefaultSelector() as wait:
            try:
                wait.register(child.stdout, selectors.EVENT_READ)
                data = bytearray()
                while wait.select(max(0, end - time.monotonic())):
                    chunk = os.read(child.stdout.fileno(), LIMIT + 1 - len(data))
                    if not chunk:
                        break
                    data.extend(chunk)
                    if len(data) > LIMIT:
                        raise Refused("output_limit")
                else:
                    raise Refused("timeout")
                code = child.wait(timeout=max(0, end - time.monotonic()))
            except subprocess.TimeoutExpired:
                raise Refused("timeout") from None
            finally:
                if child.returncode is None:
                    try:
                        os.killpg(child.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
    if code < 0 or (code and not keygen):
        raise Refused("failed")
    return data.decode("utf-8", errors="replace").strip()


def row(name, status, version=None):
    return {"name": name, "status": status, "version": version}


def probe(name, path, node):
    try:
        text = output(command(name, path, node), name == "ssh-keygen")
        if name == "ssh-keygen":
            return [row(name, "ok" if "-Y verify" in text else "unsupported")]
        if name == "python":
            lines = text.splitlines()
            if len(lines) != 3 or not re.fullmatch(VERSION, lines[0]):
                raise Refused("unrecognized")
            return [row(k, "ok", v) if re.fullmatch(VERSION, v) else
                    row(k, "missing" if v == "-" else "unrecognized")
                    for k, v in zip(("python", "telethon", "pyyaml"), lines)]
        pattern = {"bash": r"GNU bash, version ",
                   "m365": r"(?:(?:CLI for Microsoft 365|m365) )?v?"}.get(name, rf"(?:{name} )?v?")
        found = re.match(pattern + "(" + VERSION + r")(?=$|\s|\()", text, re.I)
        return [row(name, "ok", found[1]) if found else row(name, "unrecognized")]
    except Refused as exc:
        return [row(name, str(exc))]
    except (OSError, ValueError, RuntimeError):
        return [row(name, "unavailable")]


def main():
    parser = Parser(prog="check-provider-tools.py", description=__doc__, allow_abbrev=False)
    names = ("gws", "m365", "node", "python", "bash", "ssh-keygen")
    for name in names:
        parser.add_argument("--" + name, type=Path, metavar="ABSOLUTE_PATH")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    rows = []
    for name in names:
        path = getattr(args, name.replace("-", "_"))
        if path is not None:
            rows.extend(probe(name, path, args.node))
    if not rows:
        parser.error("Missing paths")
    ok = all(r["status"] == "ok" for r in rows)
    result = dict(ok=ok, reason="ok" if ok else "incomplete", tools=rows,
                  message="Checked local tools only. Account access remains unverified.",
                  next="Check separate account grants." if ok else
                       "Check trusted tool paths and missing dependencies.")
    if args.json:
        print(json.dumps(result))
    else:
        for item in rows:
            print(item["name"], item["status"], item["version"] or "")
        print(result["message"], result["next"])
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
