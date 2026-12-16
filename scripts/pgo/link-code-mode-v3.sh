#!/bin/sh
# rustc accepts one linker executable. The release image has no python3 alias.
exec "${SEN_V3_PYTHON:-python3}" "${0%.sh}.py" "$@"
