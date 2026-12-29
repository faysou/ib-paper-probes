#!/bin/bash
# The offline checks, on Linux or macOS: no TWS, no network cut, and no NautilusTrader checkout.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)

cd "$root/ibapi"
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
cargo test --locked

cd "$root"
rustfmt --check --edition 2024 nautilus/observer/main.rs
git ls-files --cached --others --exclude-standard '*.sh' | xargs shellcheck -x
ruff check .
ruff format --check .
"$root/scripts/check_outage.sh"
"$root/scripts/check_private.sh"
