#!/bin/sh
# Prove that a packaged achan starts nothing by itself. Every path is inside
# a fresh synthetic root. Needs only POSIX tools, so it also runs in the
# minimal Linux smoke container.
set -eu
binary=${1:?achan binary required}
binary=$(cd "$(dirname "$binary")" && pwd -P)/$(basename "$binary")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
base=$(cd "$work" && pwd -P)
root="$base/root"
mkdir -p "$root/operator/transports" "$root/inbox" "$base/bin" \
  "$root/Library/LaunchAgents" "$root/.config/systemd/user"

# Service managers, provider tools and remote shells are decoys that report.
for name in launchctl systemctl service crontab at osascript open \
  gws m365 telegram ssh ssh-keygen curl security codesign; do
  printf '#!/bin/sh\necho %s >> "%s/launched"\n' "$name" "$base" > "$base/bin/$name"
  chmod 700 "$base/bin/$name"
done
printf 'achan-read/v1\n' > "$root/.achan-read"
printf 'achan-rehearsal/v1\n' > "$root/.achan-rehearsal"
printf 'inbox:\n  root: inbox\n  channels: {}\n' > "$root/workspace.config.yaml"
printf '{"schema":"achan-transports/v1","transports":[]}' > "$root/operator/transports.json"

state() {
  (cd "$root" && find . | sort && find . -type f -exec cksum {} \; | sort)
}
run() {
  expected=$1
  shift
  status=0
  (cd "$root" && env -i HOME="$root" PATH="$base/bin" LC_ALL=C "$binary" "$@") \
    > "$base/out" 2>&1 || status=$?
  case " $expected " in
    *" $status "*) ;;
    *) echo "Unexpected exit $status from: achan $*" >&2; exit 1 ;;
  esac
}
state > "$base/before"
run 0 --version
run 0 manifest --json
run 0 skills list --json
run "0 1" tools check --json
run 0 tools export "$base/tools" --json
if [ -n "${2:-}" ]; then
  run 0 skills export "$base/exported" --json
  diff -r "$2" "$base/exported" >&2
  diff -r "$2/../adapters" "$base/tools/adapters" >&2
  diff "$2/../scripts/check-provider-tools.py" "$base/tools/scripts/check-provider-tools.py" >&2
fi
run 0 io list --json
if grep -q '"runnable": *true' "$base/out"; then
  echo "A default install reports a runnable provider" >&2
  exit 1
fi
run "0 1" status --json
run "0 1" doctor --json
run 1 doctor --provider gws --json
run 1 collect all --json
# The macOS relay role is an opt-in build. A package must not contain it.
# Complete arguments, so that only the missing role can refuse them.
for action in status run preview doctor once pause resume; do
  run 2 relay kakao "$action" --json
done
run 2 relay kakao export --copy /synthetic/copy --rooms /synthetic/rooms.json \
  --out /synthetic/out.json --json
for action in takeover collect rollback; do
  run 2 relay kakao "$action" --binding /synthetic/binding.json \
    --tool /synthetic/tool --json
done
state > "$base/after"
if [ "$(cat "$base/before")" != "$(cat "$base/after")" ]; then
  echo "A default command changed the synthetic root" >&2
  exit 1
fi
if [ -e "$base/launched" ]; then
  echo "A default command started: $(sort -u "$base/launched" | tr '\n' ' ')" >&2
  exit 1
fi
echo "achan starts no provider or service by default"
