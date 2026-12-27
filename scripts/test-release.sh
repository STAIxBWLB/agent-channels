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

# Simulate an unpacked standalone CLI. Only the online ticket check may retry.
mkdir "$work/apple"
cat > "$work/apple/codesign" <<'FAKE'
#!/usr/bin/env bash
set -eu
identity='anchor apple generic and certificate leaf[subject.OU] = "TEAM000001"'
case "$1 $2" in
  '--verify --strict')
    if [[ "$3" == -R ]]; then
      [[ $# == 5 && "$4" == "=$identity" && "$5" == "sample achan" ]] || exit 5
      echo signature >> "$TRACE"
      if [[ "$MODE" == invalid ]]; then exit 4; fi
    elif [[ $# == 4 && "$3" == --check-notarization ]]; then
      echo unbound >> "$TRACE"
    else
      [[ $# == 6 && "$3" == --check-notarization && "$4" == -R &&
         "$5" == "=notarized and $identity" && "$6" == "sample achan" ]] || exit 5
      echo ticket >> "$TRACE"
      if [[ "$MODE" == missing ]] ||
         [[ "$MODE" == delayed && $(grep -c '^ticket$' "$TRACE") -lt 3 ]]; then
        exit 1
      fi
    fi ;;
  '-dv --verbose=4')
    [[ $# == 3 && "$3" == "sample achan" ]] || exit 5
    echo details >> "$TRACE"
    echo 'Authority=Developer ID Application: Fixture'
    echo 'CodeDirectory flags=0x10000(runtime)'
    echo 'Timestamp=fixture' ;;
  *) exit 1 ;;
esac
FAKE
cat > "$work/apple/sleep" <<'FAKE'
#!/bin/sh
test "$1" = 10 || exit 1
echo wait >> "$TRACE"
FAKE
cat > "$work/apple/spctl" <<'FAKE'
#!/bin/sh
echo spctl >> "$TRACE"
exit 3
FAKE
chmod +x "$work/apple/"*

test_notarization() {
  local status=0 calls
  : > "$work/calls"
  env -i PATH="$work/apple:$PATH" APPLE_TEAM_ID=TEAM000001 MODE="$1" TRACE="$work/calls" \
    scripts/sign-macos-release.sh --verify "sample achan" >"$work/verify" 2>&1 || status=$?
  calls=$(paste -sd ' ' "$work/calls")
  if [[ "$status" != "$2" || "$calls" != "$3" ]]; then
    echo "Unexpected $1 verification (exit $status, calls $calls)" >&2
    exit 1
  fi
}
test_notarization ready 0 "signature details ticket"
test_notarization delayed 0 "signature details ticket wait ticket wait ticket"
test_notarization missing 1 "signature details ticket wait ticket wait ticket"
test_notarization invalid 4 "signature"

export GITHUB_SHA GITHUB_REPOSITORY=example/fixture
GITHUB_SHA=$(git rev-parse HEAD)
GIT_DIR=$(git rev-parse --absolute-git-dir)
export GIT_DIR
mkdir -p "$work/bin" "$work/tested/dist" "$work/tested/evidence"
mkdir "$work/scripts"
cp scripts/{check-versions.sh,draft-release.sh,verify-release.py,check-provider-tools.py} "$work/scripts/"
mkdir "$work/console" "$work/adapters"
cp adapters/{provider-send.sh,README.md} "$work/adapters/"
cp console/plugin.ts "$work/console/"
# Copy the allowlist and only its listed inputs into the synthetic checkout.
python3 - "$work" <<'PYTHON'
from pathlib import Path
import runpy
import shutil
import sys

skills = Path(sys.argv[1]) / "skills"
skills.mkdir()
shutil.copyfile("skills/bundle.txt", skills / "bundle.txt")
for source, _, _ in runpy.run_path("scripts/verify-release.py")["skill_files"]():
    target = skills / source.relative_to(Path("skills").resolve())
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, target)
PYTHON
grep -Fq "version: \"$version\"," console/plugin.ts || {
  echo "Console version mismatch. Update console/plugin.ts to $version." >&2
  exit 1
}
cp Cargo.toml "$work/"
cat > "$work/bin/gh" <<'FAKE'
#!/usr/bin/env bash
set -eu
case "$1 $2" in
  'api graphql') echo "$EXISTING" ;;
  'api repos/example/fixture/commits/'*)
    if [[ -e attempted ]]; then
      case "$POST_TAG" in
        unavailable) echo 0000000000000000000000000000000000000001; exit 1 ;;
        malformed) echo null; exit 0 ;;
        moved) echo 0000000000000000000000000000000000000001; exit 0 ;;
      esac
    fi
    echo "$TAG_HEAD" ;;
  'release create') [[ " $* " == *" --draft "* ]] && touch created ;;
  'release view') echo 42 ;;
  'release download')
    cp -R tested/dist draft
    if [[ "$MISMATCH" == true ]]; then echo changed > draft/extra; fi ;;
  'api --silent')
    [[ "$*" == *"repos/example/fixture/releases/42"* ]] || exit 1
    case "$*" in
      *draft=false*)
        test ! -e attempted
        touch attempted
        if [[ "$PUBLISH" == rejected ]]; then exit 1; fi
        touch published
        if [[ "$PUBLISH" == lost ]]; then exit 1; fi ;;
      *draft=true*) touch reverted ;;
      *) exit 1 ;;
    esac ;;
  'api repos/example/fixture/releases/42')
    touch readback
    id=42
    case "$READBACK" in
      unavailable) exit 1 ;;
      malformed) echo '{'; exit 0 ;;
      wrong-id) id=43 ;;
      wrong-tag) GITHUB_REF_NAME=v9.9.9 ;;
    esac
    if [[ -e published ]]; then
      printf '{"id":%s,"tag_name":"%s","draft":false,"published_at":"2026-01-01T00:00:00Z"}\n' "$id" "$GITHUB_REF_NAME"
    else
      printf '{"id":42,"tag_name":"%s","draft":true,"published_at":null}\n' "$GITHUB_REF_NAME"
    fi ;;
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
import runpy
import sys
import tarfile

payload_files = runpy.run_path("scripts/verify-release.py")["payload_files"]
for system in ("apple-darwin", "unknown-linux-gnu"):
    for arch in ("aarch64", "x86_64"):
        target = arch + "-" + system
        stem = "achan-" + sys.argv[1] + "-" + target
        archive = Path("tested/dist", stem + ".tar.gz")
        with tarfile.open(archive, "w:gz", format=tarfile.USTAR_FORMAT) as tar:
            for name, data, mode in [
                ("achan", b"fixture", 0o755),
                ("LICENSE", b"Third-party notices for achan\nRust standard library\nstaix-cli-output", 0o644),
                ("console/plugin.ts", Path("console/plugin.ts").read_bytes(), 0o644),
                *((name, source.read_bytes(), mode) for source, name, mode in payload_files()),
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
cp console/plugin.ts original
echo changed >> console/plugin.ts
reject "${verify[@]}"
grep -q "Console plugin differs" "$work/rejected"
mv original console/plugin.ts
cp skills/shared/errors.md original
echo changed >> skills/shared/errors.md
reject "${verify[@]}"
grep -q "Bundled file differs" "$work/rejected"
mv original skills/shared/errors.md
for resource in adapters/provider-send.sh scripts/check-provider-tools.py; do
  cp "$resource" original
  echo changed >> "$resource"
  reject "${verify[@]}"
  grep -q "Bundled file differs" "$work/rejected"
  mv original "$resource"
done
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
export PUBLISH=ok POST_TAG=unchanged READBACK=ok
run_draft() {
  rm -rf draft created published attempted reverted readback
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
TAG_HEAD=0000000000000000000000000000000000000001 reject run_draft "$stable" true
test ! -e created
test ! -e published

# A lost response can mean a successful write. Only a confirmed tag change
# warrants a compensating write against the exact release.
PUBLISH=lost run_draft "$stable" true
test -f readback
test ! -e reverted
PUBLISH=rejected reject run_draft "$stable" true
test -f readback
test ! -e published
test ! -e reverted
for result in unavailable malformed wrong-id wrong-tag; do
  PUBLISH=lost READBACK="$result" reject run_draft "$stable" true
  test -f readback
  test ! -e reverted
done
for outcome in ok lost; do
  for lookup in unavailable malformed; do
    PUBLISH="$outcome" POST_TAG="$lookup" reject run_draft "$stable" true
    test -f published
    test ! -e reverted
    grep -q 'Cannot verify the tag' "$work/rejected"
  done
  PUBLISH="$outcome" POST_TAG=moved reject run_draft "$stable" true
  test -f reverted
done
echo "Release policy checks passed"
