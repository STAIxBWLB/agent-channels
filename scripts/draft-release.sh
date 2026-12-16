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

read_tag_head() {
  local actual
  if ! actual=$(gh api "$repo/commits/refs/tags/$tag" --jq .sha) ||
      [[ ! "$actual" =~ ^[0-9a-f]{40}$ ]]; then
    echo "Cannot verify the tag. Check the tag and release state before retrying." >&2
    return 1
  fi
  echo "$actual"
}

check_tag() {
  local actual
  actual=$(read_tag_head) || return 1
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

# A lost response can hide a successful PATCH. Read back this exact release
# before deciding the outcome. Never retry the write on an ambiguous result.
if ! gh api --silent -X PATCH "$repo/releases/$draft" -F draft=false; then
  if ! gh api "$repo/releases/$draft" | python3 -c '
import json, sys
try:
    release = json.load(sys.stdin)
except ValueError:
    sys.exit(1)
published = (isinstance(release, dict) and release.get("id") == int(sys.argv[1])
             and release.get("tag_name") == sys.argv[2] and release.get("draft") is False
             and isinstance(release.get("published_at"), str) and release["published_at"])
sys.exit(0 if published else 1)
' "$draft" "$tag"; then
    echo "Publication unconfirmed. Inspect the release and tag before retrying." >&2
    exit 1
  fi
  echo "The publish request failed but GitHub confirms the release is public."
fi

# A failed lookup stops the run without changing the release. Only a valid
# commit SHA different from the tested one warrants a compensating write.
actual=$(read_tag_head)
if [[ "$actual" != "$head" ]]; then
  echo "Release tag moved after publication. Check the tag before retrying." >&2
  gh api --silent -X PATCH "$repo/releases/$draft" -F draft=true
  exit 1
fi
