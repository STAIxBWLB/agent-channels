#!/usr/bin/env python3
"""Collect notices from the locked runtime dependencies of achan for one target."""

import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
TARGET = sys.argv[1]


def cargo(*args):
    return subprocess.check_output(
        ["cargo", *args, "--locked", "--offline"], cwd=ROOT, text=True
    )


def licenses(package):
    home = Path(package["manifest_path"]).parent
    # cli-output's Rust crate lives in rust/ and the license covers the repository.
    if package["name"] == "staix-cli-output":
        return [home.parent / "LICENSE"]
    files = sorted(
        path for path in home.rglob("*")
        if path.is_file() and path.name.upper().startswith(("LICENSE", "COPYING", "NOTICE"))
    )
    if not files:
        sys.exit(f"No license notice for {package['name']} {package['version']}")
    # Choose MIT where offered. Keep any accompanying Unicode and BSD notices.
    if (home / "LICENSE-MIT").is_file():
        files = [p for p in files if p.name not in ("LICENSE-APACHE", "COPYING")]
    return files


metadata = json.loads(cargo("metadata", "--format-version", "1", "--filter-platform", TARGET))
packages = {(p["name"], "v" + p["version"]): p for p in metadata["packages"]}
tree = cargo("tree", "-p", "achan-cli", "-e", "normal,no-proc-macro", "--target",
             TARGET, "--prefix", "none", "--format", "{p}")
rust = subprocess.check_output(["rustc", "--version"], text=True).split()[1]
std = ROOT / "scripts" / "licenses" / f"rust-standard-library-{rust}"
sdk = ROOT / "scripts" / "licenses" / "open-xml-sdk-3.5.1"
notices = {
    std.read_text(encoding="utf-8"): [f"Rust standard library {rust}"],
    sdk.read_text(encoding="utf-8").strip(): ["Open XML SDK 3.5.1 (schema data)"],
}
for key in sorted({tuple(line.split()[:2]) for line in tree.splitlines()}):
    package = packages[key]
    if not package["source"]:
        continue
    for path in licenses(package):
        text = path.read_text(encoding="utf-8").strip()
        if not text:
            sys.exit(f"Empty notice for {key[0]}")
        notices.setdefault(text, []).append(" ".join(key))

print("\nThird-party notices for achan")
for notice, names in notices.items():
    print(f"\n{'-' * 72}\n{', '.join(names)}\n\n{notice.strip()}")
