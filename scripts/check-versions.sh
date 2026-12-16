#!/usr/bin/env bash
# The prerelease suffix distinguishes a draft rehearsal of the same binary version.
set -euo pipefail
cd "$(dirname "$0")/.."
tag=${1:?expected a release tag}
version=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\([^"]*\)"$/\1/p' Cargo.toml)
if [[ ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[a-zA-Z0-9]+([.-][a-zA-Z0-9]+)*)?$ ]] ||
    [[ "${tag%%-*}" != "v$version" ]]; then
  echo "Expected v$version or a prerelease of that version" >&2
  exit 1
fi
echo "$version"
