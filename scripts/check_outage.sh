#!/bin/bash
# Parses every shell script and runs the outage tool's tests. CI also runs this on macOS, where
# the tool runs on bash 3.2 and BSD tools.
set -euo pipefail

cd "$(dirname "$0")/.."
git ls-files --cached --others --exclude-standard '*.sh' | while IFS= read -r script; do
    /bin/bash -n "$script"
done
cd nautilus
PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=outage python3 -m unittest discover -s tests
