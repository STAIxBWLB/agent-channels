#!/usr/bin/env bash
# Run a skill helper with the shared Python runtime.

set -euo pipefail
SKILL_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"

# BEGIN shared runtime resolution
# Source: envs/default/REFERENCE.md
find_managed_runtime() {
    local dir="$1" override="$2" relative="$3" check="$4" candidate root shared_home
    if [[ -n "$override" ]] && test "$check" "$override"; then
        printf '%s\n' "$override"
        return 0
    fi

    shared_home="${AGENTHUB_HOME:-$HOME/.agenthub}"
    candidate="$shared_home/skills/env/current/$relative"
    if [[ "$shared_home" == /* ]] && test "$check" "$candidate"; then
        printf '%s\n' "$candidate"
        return 0
    fi

    while [[ "$dir" != "/" ]]; do
        # Keep the retired runtime outside the checkout walk-up.
        [[ "$dir" -ef "$HOME/.maru" ]] && break
        for root in "$dir/env" "$dir/envs/default" "$dir/skills/envs/default"; do
            candidate="$root/$relative"
            if test "$check" "$candidate"; then
                printf '%s\n' "$candidate"
                return 0
            fi
        done
        dir="${dir%/*}"
        dir="${dir:-/}"
    done
    return 1
}

find_env_runtime() {
    local runtime
    if runtime="$(find_managed_runtime "$1" "$2" "$3" -x)"; then
        printf '%s\n' "$runtime"
    elif runtime="$(type -P "$4")"; then
        printf 'Warning: using %s from PATH. Build the shared skill environment with askill env sync --apply.\n' "$4" >&2
        printf '%s\n' "$runtime"
    else
        printf 'Error: %s is unavailable. Run askill env sync --apply.\n' "$4" >&2
        return 1
    fi
}
# END shared runtime resolution

PYTHON="$(find_env_runtime "$SKILL_DIR" "${SKILL_PYTHON:-}" .venv/bin/python3 python3)"

# Export the resolved runtime so venv/node-based steps work in a bare session too.
case "$PYTHON" in
  */.venv/bin/python3)
    _ENV_ROOT="$(cd "$(dirname "$PYTHON")/../.." && pwd -P)"
    export VIRTUAL_ENV="$_ENV_ROOT/.venv"
    case ":$PATH:" in *":$_ENV_ROOT/.venv/bin:"*) ;; *) PATH="$_ENV_ROOT/.venv/bin:$PATH";; esac
    export PATH
    if [[ -d "$_ENV_ROOT/node_modules" ]]; then
      case ":${NODE_PATH:-}:" in *":$_ENV_ROOT/node_modules:"*) ;; *) NODE_PATH="$_ENV_ROOT/node_modules${NODE_PATH:+:$NODE_PATH}"; export NODE_PATH;; esac
    fi
    ;;
esac
exec "$PYTHON" "$@"
