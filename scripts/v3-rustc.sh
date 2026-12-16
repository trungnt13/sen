#!/bin/sh
set -eu

# Keep this order local to the Code Mode executable, not its dependencies
# or other binaries built by the same Cargo invocation.
if [ "${CARGO_BIN_NAME:-}" = codex-code-mode-host ]; then
    set -- "$@" "-Clinker=$(dirname "$0")/pgo/link-code-mode-v3.sh"
fi

# Permit parallel compilation, but only one memory-intensive Fat LTO at a time.
if [ -n "${CARGO_BIN_NAME:-}" ]; then
    exec flock --no-fork "$CARGO_TARGET_DIR/v3-link.lock" "$@"
fi
exec "$@"
