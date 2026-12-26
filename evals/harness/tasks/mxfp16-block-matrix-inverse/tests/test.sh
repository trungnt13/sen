#!/bin/bash
set -euo pipefail
chmod 0700 /logs/verifier
exec python3 -I /tests/grade.py
