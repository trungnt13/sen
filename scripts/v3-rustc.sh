#!/bin/sh
set -eu

# Symbol names contain a crate ID that Cargo derives from the version of SEN and from
# build settings such as the optimization level or stripping. A fixed ID lets the
# compiler repeat its layout and keeps the pinned function lists valid.
case ${CARGO_MANIFEST_DIR:-} in
*/registry/src/* | */git/checkouts/*) id=${CARGO_PKG_NAME:-}-${CARGO_PKG_VERSION:-} ;;
"${0%/scripts/*}"/*) id=sen ;;
*) id=${CARGO_PKG_NAME:-}-${CARGO_PKG_VERSION:-} ;;
esac
if [ "$id" != - ]; then
    for arg; do
        shift
        case $arg in metadata=*) arg=metadata=$id ;; esac
        set -- "$@" "$arg"
    done
fi

# Dependencies use the regular linker. Each executable gets its own layout,
# which needs the bitcode that rustc would otherwise delete before linking.
# Permit parallel compilation, but only one memory-intensive Fat LTO at a time.
if [ -n "${CARGO_BIN_NAME:-}" ]; then
    set -- "$@" -Csave-temps "-Clinker=$(dirname "$0")/pgo/link-v3.sh"
    exec flock --no-fork "$CARGO_TARGET_DIR/v3-link.lock" "$@"
fi
exec "$@"
