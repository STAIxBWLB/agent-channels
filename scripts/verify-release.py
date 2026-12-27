#!/usr/bin/env python3
"""Check one archive before extraction, or the full set against native smoke runs."""

import argparse
import hashlib
import re
from pathlib import Path
import sys
import tarfile

TARGETS = (
    "aarch64-apple-darwin", "x86_64-apple-darwin",
    "aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu",
)


def require(condition, message):
    if not condition:
        sys.exit(message)


def skill_files():
    # Keep one allowlist for the binary, cross-built archives and verification.
    root = Path(__file__).resolve().parents[1] / "skills"
    last = ""
    for line in (root / "bundle.txt").read_text(encoding="utf-8").splitlines():
        name, _, source = line.partition(" ")
        source = source or name
        require(all(re.fullmatch("[A-Za-z0-9_-][A-Za-z0-9_.-]*", part)
                    for file in (name, source) for part in file.split("/")),
                "Unsafe skill path. Check skills/bundle.txt.")
        require(name > last, "Sort and deduplicate skills/bundle.txt.")
        last = name
        file = root / source
        require(file.is_file() and file.resolve() == file,
                f"Expected a regular skill file at skills/{source}.")
        yield file, "skills/" + name, 0o755 if name.endswith(".sh") else 0o644


def payload_files():
    yield from skill_files()
    root = Path(__file__).resolve().parents[1]
    # These are operator resources. No skill export or link can install them.
    for name in ("adapters/provider-send.sh", "adapters/README.md", "scripts/check-provider-tools.py"):
        file = root / name
        require(file.is_file() and file.resolve() == file, "Unsafe adapter resource")
        yield file, name, 0o644


def verify(directory, stem):
    archive = directory / (stem + ".tar.gz")
    checksum = directory / (stem + ".sha256")
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    require(checksum.read_bytes() == f"{digest}  {archive.name}\n".encode(),
            f"Incorrect checksum or filename for {stem}")
    with tarfile.open(archive, "r:gz") as tar:
        plugin = "console/plugin.ts"
        skills = list(payload_files())
        require(tar.getnames() == ["achan", "LICENSE", plugin] + [name for _, name, _ in skills],
                "Unexpected archive members")
        modes = [0o755, 0o644, 0o644] + [mode for _, _, mode in skills]
        for member, mode in zip(tar.getmembers(), modes):
            require(member.isfile() and member.size > 0 and member.mode == mode
                    and member.uid == member.gid == 0
                    and member.uname == member.gname == "root"
                    and not member.pax_headers, "Unexpected metadata for " + member.name)
        require(tar.extractfile(plugin).read() == (Path(__file__).resolve().parents[1] / plugin).read_bytes(),
                "Console plugin differs from the release source. Rebuild the archive.")
        for source, name, _ in skills:
            require(tar.extractfile(name).read() == source.read_bytes(),
                    f"Bundled file differs from the release source. Rebuild {name}.")
        license_text = tar.extractfile("LICENSE").read()
        require(b"Third-party notices for achan" in license_text and
                b"Rust standard library" in license_text and b"staix-cli-output" in license_text,
                "Missing third-party notices")
    return digest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tag")
    parser.add_argument("directory", type=Path)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--target", choices=TARGETS)
    group.add_argument("--evidence", type=Path)
    args = parser.parse_args()
    targets = [args.target] if args.target else TARGETS
    stems = {t: f"achan-{args.tag}-{t}" for t in targets}
    files = {stem + ext for stem in stems.values() for ext in (".tar.gz", ".sha256")}
    require({p.name for p in args.directory.iterdir()} == files, "Unexpected release files")
    signed = True
    for target, stem in stems.items():
        digest = verify(args.directory, stem)
        if args.target:
            print(digest)
            return
        proof = (args.evidence / target).read_bytes()
        if proof == f"{digest} signed=false\n".encode():
            if target.endswith("-apple-darwin"):
                signed = False
        else:
            require(target.endswith("-apple-darwin") and proof == f"{digest} signed=true\n".encode(),
                    "Missing or inconsistent smoke result for " + target)
    print("signed=" + str(signed).lower())


if __name__ == "__main__":
    main()
