#!/usr/bin/env bash
# Run only in the release job after verifying checksums, smoke results and provenance.
set -euo pipefail
tag=${GITHUB_REF_NAME:?}
repo="repos/${GITHUB_REPOSITORY:?}"
head=$(git rev-parse HEAD)
test "$GITHUB_REF" = "refs/tags/$tag"
test "$GITHUB_SHA" = "$head"
scripts/check-versions.sh "$tag" >/dev/null
case "$SIGNED" in true|false) ;; *) exit 1 ;; esac

check_tag() {
  local actual
  actual=$(gh api "$repo/commits/refs/tags/$tag" --jq .sha)
  [[ "$actual" == "$head" ]] || { echo "Release tag moved" >&2; return 1; }
}

check_tag
# Look up pending drafts as well as published releases. Never overwrite an
# existing asset or change a published release on a retry.
# The variables below are GraphQL parameters.
# shellcheck disable=SC2016
id=$(gh api graphql -F owner='{owner}' -F name='{repo}' -f tag="$tag" -f query='
  query($owner:String!, $name:String!, $tag:String!) {
    repository(owner:$owner, name:$name) { release(tagName:$tag) { databaseId isDraft } }
  }' --jq '.data.repository.release | if . == null then "absent" elif .isDraft then .databaseId else "published" end')
if [[ "$id" == absent ]]; then
  notes="Requires macOS 13 or later, or Linux with glibc 2.17 or later."
  if [[ "$SIGNED" != true ]]; then
    notes="$notes Draft only. macOS signing and notarization were not verified for both targets."
  fi
  gh release create "$tag" --verify-tag --target "$head" --draft --notes "$notes" tested/dist/*
elif [[ ! "$id" =~ ^[0-9]+$ ]]; then
  echo "Refusing to modify an existing release" >&2
  exit 1
fi

draft_id() {
  gh release view "$tag" --json databaseId,isDraft,tagName --jq \
    "select(.isDraft and .tagName == \"$tag\") | .databaseId"
}
draft=$(draft_id)
[[ "$draft" =~ ^[0-9]+$ && ( "$id" == absent || "$id" == "$draft" ) ]]
check_tag
gh release download "$tag" --dir draft
diff -qr tested/dist draft
test "$(draft_id)" = "$draft"
check_tag
echo "All eight draft files match the tested files byte for byte."
if [[ "$tag" == *-* || "$SIGNED" != true ]]; then
  echo "Keeping the draft unpublished. Tag $tag, both macOS signatures verified: $SIGNED."
  exit 0
fi

# Tag reads and release writes are separate API calls. Recheck even if the
# publish response was lost, and return this release to draft on a moved tag.
result=0
gh api --silent -X PATCH "$repo/releases/$draft" -F draft=false || result=$?
if ! check_tag; then
  gh api --silent -X PATCH "$repo/releases/$draft" -F draft=true
  exit 1
fi
exit "$result"
