#!/usr/bin/env bash
# Sign only on a disposable runner. Verification operates on the unpacked binary.
set -euo pipefail

names=(APPLE_TEAM_ID APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD KEYCHAIN_PASSWORD
  APPLE_API_KEY APPLE_API_KEY_ID APPLE_API_ISSUER_ID)

output() {
  echo "$1"
  if [[ -n "${GITHUB_OUTPUT:-}" ]]; then echo "$1" >>"$GITHUB_OUTPUT"; fi
}

verify_binary() {
  local binary="$1" details
  [[ "${APPLE_TEAM_ID:-}" =~ ^[A-Z0-9]{10}$ ]] || { echo "Invalid APPLE_TEAM_ID" >&2; exit 1; }
  codesign --verify --strict \
    -R "=anchor apple generic and certificate leaf[subject.OU] = \"$APPLE_TEAM_ID\"" "$binary"
  details="$(codesign -dv --verbose=4 "$binary" 2>&1)"
  grep -E '^Authority=Developer ID Application:' <<<"$details" >/dev/null
  grep -E '^CodeDirectory .*flags=.*[(]runtime[)]' <<<"$details" >/dev/null
  grep -E '^Timestamp=.' <<<"$details" >/dev/null
  if grep -Ei '^Timestamp=(none|not set)' <<<"$details" >/dev/null; then
    echo "The signature lacks a secure timestamp" >&2
    exit 1
  fi
}

if [[ "${1:-}" == --verify ]]; then
  binary=${2:?unpacked executable required}
  verify_binary "$binary"
  # A standalone CLI has no app bundle. Allow time for its online ticket
  # to propagate while requiring the same Developer ID team on every lookup.
  requirement="=notarized and anchor apple generic and certificate leaf[subject.OU] = \"$APPLE_TEAM_ID\""
  for attempt in 1 2 3; do
    if codesign --verify --strict --check-notarization -R "$requirement" "$binary"; then
      exit 0
    fi
    if [[ "$attempt" != 3 ]]; then sleep 10; fi
  done
  echo "Notarization check failed. Check the team and the notary submission status." >&2
  exit 1
fi

binary=${1:?executable required}
missing=()
for var in "${names[@]}"; do
  if [[ -z "${!var:-}" ]]; then missing+=("$var"); fi
done
if (( ${#missing[@]} )); then
  echo "::warning::Draft only. Missing macOS signing values: ${missing[*]}" >&2
  output signed=false
  exit 0
fi
[[ "$APPLE_TEAM_ID" =~ ^[A-Z0-9]{10}$ ]] || { echo "Invalid APPLE_TEAM_ID" >&2; exit 1; }
[[ "${GITHUB_ACTIONS:-}" == true ]] ||
  { echo "Signing replaces the keychain search list: run it in the release workflow" >&2; exit 1; }

umask 077
work="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/achan-signing.XXXXXX")"
keychain="$work/signing.keychain-db"
cleanup() {
  security delete-keychain "$keychain" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT
printf '%s' "$APPLE_CERTIFICATE" | base64 --decode >"$work/identity.p12"
security create-keychain -p "$KEYCHAIN_PASSWORD" "$keychain"
security list-keychains -d user -s "$keychain"
security unlock-keychain -p "$KEYCHAIN_PASSWORD" "$keychain"
security set-keychain-settings -t 21600 -u "$keychain"
security import "$work/identity.p12" -f pkcs12 -k "$keychain" \
  -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign >/dev/null
security set-key-partition-list -S apple-tool:,apple:,codesign: -s \
  -k "$KEYCHAIN_PASSWORD" "$keychain" >/dev/null
identity="$(security find-identity -v -p codesigning "$keychain" |
  awk '/"Developer ID Application:/ {print $2}')"
[[ "$identity" =~ ^[[:xdigit:]]{40}$ ]] ||
  { echo "Expected exactly one Developer ID Application identity" >&2; exit 1; }

codesign --force --options runtime --timestamp --sign "$identity" "$binary"
verify_binary "$binary"

case "$APPLE_API_KEY" in
  '-----BEGIN PRIVATE KEY-----'*) printf '%s' "$APPLE_API_KEY" >"$work/notary-key.p8" ;;
  *) printf '%s' "$APPLE_API_KEY" | tr -d '[:space:]' | base64 --decode >"$work/notary-key.p8" ;;
esac
grep -Fx -- '-----BEGIN PRIVATE KEY-----' "$work/notary-key.p8" >/dev/null
ditto -c -k --keepParent "$binary" "$work/achan.zip"
xcrun notarytool submit "$work/achan.zip" \
  --key "$work/notary-key.p8" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER_ID" \
  --wait --output-format json >"$work/notary-result.json" 2>"$work/notary-error" || {
    echo "Notarization failed. Check the signing configuration and notary history." >&2
    exit 1
  }
jq -e '.status == "Accepted"' "$work/notary-result.json" >/dev/null
output signed=true
