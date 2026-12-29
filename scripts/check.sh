#!/bin/bash
# The offline checks: no TWS, no network cut, and no NautilusTrader checkout.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)

cd "$root/ibapi"
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
cargo test --locked

cd "$root"
rustfmt --check --edition 2024 nautilus/observer/main.rs
shellcheck -x nautilus/build.sh nautilus/outage/suite.sh nautilus/outage/lib/*.sh ibapi/sessions/*.sh scripts/*.sh
ruff check .
ruff format --check .

cd "$root/nautilus"
PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=outage python3 -m unittest discover -s tests

"$root/scripts/check_private.sh"
