#!/usr/bin/env bash
# Offline release-policy tests with synthetic archives and a fake gh.
set -euo pipefail
cd "$(dirname "$0")/.."
tag=${1:?expected a release tag}
version=$(scripts/check-versions.sh "$tag")
stable="v$version"
rc="$stable-rc.1"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

reject() {
  if "$@" >"$work/rejected" 2>&1; then
    echo "Unexpected success: $*" >&2
    exit 1
  fi
}
test "$(scripts/check-versions.sh "$stable")" = "$version"
test "$(scripts/check-versions.sh "$rc")" = "$version"
for bad in "v9$version" "v9$version-rc.1" "$version" "$stable-" "$stable-rc/1"; do
  reject scripts/check-versions.sh "$bad"
done
env -i PATH="$PATH" APPLE_TEAM_ID=EXAMPLE \
  scripts/sign-macos-release.sh unused >"$work/status" 2>"$work/warnings"
grep -qx 'signed=false' "$work/status"
grep -q 'APPLE_CERTIFICATE' "$work/warnings"

export GITHUB_SHA GITHUB_REPOSITORY=example/fixture
GITHUB_SHA=$(git rev-parse HEAD)
GIT_DIR=$(git rev-parse --absolute-git-dir)
export GIT_DIR
mkdir -p "$work/bin" "$work/tested/dist" "$work/tested/evidence"
mkdir "$work/scripts"
cp scripts/{check-versions.sh,draft-release.sh,verify-release.py} "$work/scripts/"
cp Cargo.toml "$work/"
cat > "$work/bin/gh" <<'FAKE'
#!/usr/bin/env bash
set -eu
case "$1 $2" in
  'api graphql') echo "$EXISTING" ;;
  'api repos/example/fixture/commits/'*) echo "$TAG_HEAD" ;;
  'release create') [[ " $* " == *" --draft "* ]] && touch created ;;
  'release view') echo 42 ;;
  'release download')
    cp -R tested/dist draft
    if [[ "$MISMATCH" == true ]]; then echo changed > draft/extra; fi ;;
  'api --silent') [[ "$*" == *"draft=false" ]] && touch published ;;
  *) exit 1 ;;
esac
FAKE
chmod +x "$work/bin/gh"
export PATH="$work/bin:$PATH"
cd "$work"
test "$(command -v gh)" = "$work/bin/gh"

python3 - "$rc" <<'PY'
from pathlib import Path
import hashlib
import io
import sys
import tarfile

for system in ("apple-darwin", "unknown-linux-gnu"):
    for arch in ("aarch64", "x86_64"):
        target = arch + "-" + system
        stem = "achan-" + sys.argv[1] + "-" + target
        archive = Path("tested/dist", stem + ".tar.gz")
        with tarfile.open(archive, "w:gz", format=tarfile.USTAR_FORMAT) as tar:
            for name, data, mode in [
                ("achan", b"fixture", 0o755),
                ("LICENSE", b"Third-party notices for achan\nRust standard library\nstaix-cli-output", 0o644),
            ]:
                item = tarfile.TarInfo(name)
                item.size, item.mode = len(data), mode
                item.uname = item.gname = "root"
                tar.addfile(item, io.BytesIO(data))
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        Path("tested/dist", stem + ".sha256").write_text(f"{digest}  {archive.name}\n")
        signed = "true" if system == "apple-darwin" else "false"
        Path("tested/evidence", target).write_text(f"{digest} signed={signed}\n")
PY

verify=(scripts/verify-release.py "$rc" tested/dist --evidence tested/evidence)
test "$("${verify[@]}")" = signed=true
proof=tested/evidence/aarch64-apple-darwin
sed 's/signed=true/signed=false/' "$proof" > unsigned
mv unsigned "$proof"
test "$("${verify[@]}")" = signed=false
cp "$proof" original
echo wrong > "$proof"
reject "${verify[@]}"
mv original "$proof"
archive=tested/dist/achan-$rc-aarch64-apple-darwin.tar.gz
cp "$archive" original
echo corrupt >> "$archive"
reject "${verify[@]}"
mv original "$archive"

export EXISTING=absent TAG_HEAD="$GITHUB_SHA" MISMATCH=false
run_draft() {
  rm -rf draft created published
  GITHUB_REF="refs/tags/$1" GITHUB_REF_NAME="$1" SIGNED="$2" scripts/draft-release.sh > result
}
run_draft "$rc" true
test -f created
test ! -e published
run_draft "$stable" false
test -f created
test ! -e published
run_draft "$stable" true
test -f published
MISMATCH=true reject run_draft "$stable" true
test ! -e published
EXISTING=published reject run_draft "$stable" true
test ! -e created
test ! -e published
TAG_HEAD=moved reject run_draft "$stable" true
test ! -e created
test ! -e published
echo "Release policy checks passed"
