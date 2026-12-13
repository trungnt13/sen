#!/bin/sh
set -eu

# Permit parallel compilation, but only one memory-intensive Fat LTO at a time.
if [ -n "${CARGO_BIN_NAME:-}" ]; then
    exec flock --no-fork "$CARGO_TARGET_DIR/v3-link.lock" "$@"
fi
exec "$@"
