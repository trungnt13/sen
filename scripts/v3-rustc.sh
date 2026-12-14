#!/bin/sh
set -eu

# Pack the V8 startup path into fewer executable pages in the helper only.
if [ "${CARGO_BIN_NAME:-}" = codex-code-mode-host ] && [ -n "${SEN_V8_ORDER:-}" ]; then
    set -- "$@" -Clink-arg=-Xlinker "-Clink-arg=--symbol-ordering-file=$SEN_V8_ORDER" -Clink-arg=-Wl,--no-warn-symbol-ordering
fi

# Permit parallel compilation, but only one memory-intensive Fat LTO at a time.
if [ -n "${CARGO_BIN_NAME:-}" ]; then
    exec flock --no-fork "$CARGO_TARGET_DIR/v3-link.lock" "$@"
fi
exec "$@"
