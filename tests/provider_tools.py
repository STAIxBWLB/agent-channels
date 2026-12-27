#!/usr/bin/env python3
"""Synthetic operator probes. No installed provider CLI or account is needed."""
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/check-provider-tools.py"


class Tools(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="PRIVATE_PATH")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.marker = self.root / "attempt"

    def fake(self, filename, content):
        path = self.root / filename
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("#!/bin/sh\n" + content + "\n")
        path.chmod(0o700)
        return path

    def check(self, *flags, code=0):
        result = subprocess.run([sys.executable, "-IB", SCRIPT, "--json", *flags],
                                cwd=self.root, capture_output=True, text=True, timeout=20,
                                env=dict(PATH=str(self.root), HOME=str(self.root), PRIVATE_ENV="bad"))
        self.assertNotIn("PRIVATE", result.stdout + result.stderr)
        self.assertNotIn(str(self.root), result.stdout + result.stderr)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        if code == 2:
            return
        self.assertEqual(result.stderr, "")
        value = json.loads(result.stdout)
        self.assertEqual(value["ok"], code == 0)
        return {item["name"]: (item["status"], item["version"]) for item in value["tools"]}

    def test_npm_gws_never_runs_the_installer(self):
        shim = self.fake("pkg/run.js", f"touch '{self.marker}'")
        gws = self.root / "gws"
        gws.symlink_to(shim)
        self.assertEqual(self.check("--gws", gws, code=1)["gws"], ("missing", None))
        self.fake("pkg/bin/gws", """
test -z "$PRIVATE_ENV" && test "$PWD" = "$HOME" && test "$1" = --version || exit 1
echo PRIVATE_PROVIDER_WARNING >&2
echo 'gws 0.3.4'
echo PRIVATE_PROVIDER_DIAGNOSTIC""")
        self.assertEqual(self.check("--gws", gws)["gws"], ("ok", "0.3.4"))
        self.assertFalse(self.marker.exists())

    def test_trusted_node_only(self):
        js = self.root / "index.js"
        js.write_text("#!/usr/bin/env node\n")
        js.chmod(0o700)
        self.fake("node", f"touch '{self.marker}'")
        self.assertEqual(self.check("--m365", js, code=1)["m365"][0], "node_required")
        node = self.fake("supplied-node", """
case "$#" in
  1) echo v20.3.4 ;;
  2) test "$2" = "--version" && echo 'CLI for Microsoft 365 v11.10.0' && echo PRIVATE_HELP ;;
esac""")
        self.assertEqual(self.check("--m365", js, "--node", node),
                         {"m365": ("ok", "11.10.0"), "node": ("ok", "20.3.4")})
        self.assertFalse(self.marker.exists())

    def test_no_path_fallback_or_private_errors(self):
        self.fake("gws", f"touch '{self.marker}'")
        disabled = self.fake("disabled", "exit 1")
        disabled.chmod(0o600)
        failure = self.fake("failure", "echo PRIVATE_INPUT >&2; exit 1")
        rows = self.check("--gws", "gws", "--m365", disabled, "--python", failure, code=1)
        self.assertEqual([rows[k][0] for k in ("gws", "m365", "python")],
                         ["absolute_path_required", "not_executable", "failed"])
        self.assertFalse(self.marker.exists())
        self.check("--PRIVATE_VALUE", code=2)
        self.check(code=2)

    def test_venv_metadata_without_import_or_pth_hooks(self):
        python = self.root / "bin/python3"
        python.parent.mkdir()
        python.symlink_to(sys.executable)
        self.root.joinpath("pyvenv.cfg").write_text(f"home = {Path(sys.executable).parent}\n")
        packages = self.root / "lib" / ("python%d.%d" % sys.version_info[:2]) / "site-packages"
        packages.mkdir(parents=True)
        code = f"import pathlib; pathlib.Path({str(self.marker)!r}).touch()\n"
        (packages / "decoy.pth").write_text(code)
        (packages / "telethon.py").write_text(code)
        for name, version in [("Telethon", "1.2.3"), ("PyYAML", "6.0.1")]:
            info = packages / f"{name}-{version}.dist-info"
            info.mkdir()
            info.joinpath("METADATA").write_text(f"Name: {name}\nVersion: {version}\n")
        rows = self.check("--python", python)
        self.assertEqual(rows["telethon"], ("ok", "1.2.3"))
        self.assertEqual(rows["pyyaml"], ("ok", "6.0.1"))
        self.assertFalse(self.marker.exists())

    def test_missing_dependency_and_verifier_capability(self):
        python = self.fake("python", "printf '3.9.1\\n-\\n6.1.1\\n'")
        bash = self.fake("bash", "echo 'GNU bash, version 3.2.12(1)-release'")
        keygen = self.fake("keygen", 'test "$1" = "-?" && echo "-Y verify" >&2; exit 1')
        rows = self.check("--python", python, "--bash", bash, "--ssh-keygen", keygen, code=1)
        self.assertEqual(rows["telethon"], ("missing", None))
        self.assertEqual(rows["bash"], ("ok", "3.2.12"))
        self.assertEqual(rows["ssh-keygen"], ("ok", None))

    def test_excess_output_and_timeout(self):
        probe = runpy.run_path(str(SCRIPT))["probe"]
        large = self.fake("large", "while :; do echo PRIVATE_OUTPUT; done")
        self.assertEqual(probe("m365", large, None)[0]["status"], "output_limit")
        late = self.fake("late", "exec /bin/sleep 5")
        with patch.dict(probe.__globals__, TIMEOUT=0.1):
            self.assertEqual(probe("m365", late, None)[0]["status"], "timeout")


if __name__ == "__main__":
    unittest.main()
