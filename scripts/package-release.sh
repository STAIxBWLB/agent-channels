#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
tag=${1:?expected a tag}
target=${2:?expected a Rust target}
scripts/check-versions.sh "$tag" >/dev/null
case "$target" in
  aarch64-apple-darwin|x86_64-apple-darwin|aarch64-unknown-linux-gnu|x86_64-unknown-linux-gnu) ;;
  *) echo "Unsupported release target" >&2; exit 1 ;;
esac
binary="target/$target/release/achan"
test -x "$binary"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cat LICENSE >"$work/LICENSE"
scripts/notices.py "$target" >>"$work/LICENSE"
mkdir -p dist
# Create the ustar headers from scratch. Never inherit user names, xattrs,
# PAX records, resource forks or the name of the temporary directory.
python3 - "$binary" "$work/LICENSE" "dist/achan-$tag-$target" <<'PY'
import gzip
import hashlib
from pathlib import Path
import runpy
import sys
import tarfile

payload_files = runpy.run_path('scripts/verify-release.py')['payload_files']
binary, license_file, stem = sys.argv[1:]
archive = Path(stem + ".tar.gz")
with archive.open("wb") as output, gzip.GzipFile(filename="", mode="wb", fileobj=output, mtime=0) as gz:
    with tarfile.open(mode="w|", fileobj=gz, format=tarfile.USTAR_FORMAT) as tar:
        for source, name, mode in [
            (binary, "achan", 0o755),
            (license_file, "LICENSE", 0o644),
            ("console/plugin.ts", "console/plugin.ts", 0o644),
            *payload_files(),
        ]:
            info = tarfile.TarInfo(name)
            info.uname = info.gname = "root"
            info.mode = mode
            info.size = Path(source).stat().st_size
            with open(source, "rb") as contents:
                tar.addfile(info, contents)
digest = hashlib.sha256(archive.read_bytes()).hexdigest()
Path(stem + ".sha256").write_text(f"{digest}  {archive.name}\n", encoding="ascii")
PY
