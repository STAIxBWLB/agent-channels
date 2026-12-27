#!/usr/bin/env bash
# Unpack the checked bytes and exercise this exact executable without network.
set -euo pipefail
tag=${1:?release tag required}
target=${2:?target required}
archive=${3:?archive required}
version=$(scripts/check-versions.sh "$tag")
test "$(basename "$archive")" = "achan-$tag-$target.tar.gz"
digest=$(scripts/verify-release.py "$tag" "$(dirname "$archive")" --target "$target")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar -xzf "$archive" -C "$work"
cp tests/fixtures/sanitize/clean.pdf scripts/check-inert.sh "$work/"
signed=${SIGNED:-false}
case "$target" in
  *-apple-darwin)
    arch=${target%%-*}
    [[ "$arch" != aarch64 ]] || arch=arm64
    test "$(uname -m)" = "$arch"
    test "$(lipo -archs "$work/achan")" = "$arch"
    otool -l "$work/achan" | awk '
      $1 == "cmd" { rpath = ($2 == "LC_RPATH") }
      rpath && $1 == "path" && $2 == "/usr/lib/swift" { found = 1 }
      END { if (!found) { print "Missing Swift LC_RPATH" > "/dev/stderr"; exit 1 } }
    '
    if [[ "$signed" == true ]]; then
      scripts/sign-macos-release.sh --verify "$work/achan"
    else
      test "$signed" = false
    fi
    (
      cd "$work"
      offline=(sandbox-exec -p '(version 1)(allow default)(deny network*)')
      actual=$("${offline[@]}" ./achan --version)
      test "$actual" = "achan $version"
      "${offline[@]}" ./check-inert.sh ./achan ./skills >&2
      "${offline[@]}" ./achan sanitize inspect clean.pdf --json
    ) >"$work/report.json"
    ;;
  *-unknown-linux-gnu)
    test "$signed" = false
    test "$(uname -m)" = "${target%%-*}"
    case "$target" in
      x86_64-*) image=quay.io/pypa/manylinux2014_x86_64@sha256:87d00d62fe5a878c2ac82a1b6dd025b930ff665db6204298eff11f5d13cd0c35 ;;
      aarch64-*) image=quay.io/pypa/manylinux2014_aarch64@sha256:3f24d3bca8d61e80cd0fe38806b5f437115066c743d535629ab5c8fa81c4092c ;;
    esac
    docker run --rm --network none --volume "$work:/smoke:ro" --workdir /smoke \
      --env "VERSION=$version" "$image" /bin/sh -ec '
        test "$(getconf GNU_LIBC_VERSION)" = "glibc 2.17"
        actual=$(./achan --version)
        test "$actual" = "achan $VERSION"
        ./check-inert.sh ./achan ./skills >&2
        ./achan sanitize inspect clean.pdf --json
      ' >"$work/report.json"
    ;;
esac
jq -e -s 'length == 1 and (.[0] | .contract == "doc-sanitize-report-v1" and
  .format == "pdf" and .clean == true and .fields == {} and .refusals == [])' \
  "$work/report.json" >/dev/null
echo "achan $version inspected clean.pdf offline on $target" >&2
echo "$digest signed=$signed"
