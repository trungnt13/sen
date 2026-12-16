#!/bin/sh
set -eu
cd /app
if PYTHONPATH=/app timeout 10 python /tests/check.py; then
    echo 1 > /logs/verifier/reward.txt
else
    echo 0 > /logs/verifier/reward.txt
fi
