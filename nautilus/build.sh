#!/bin/bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
checkout=${NAUTILUS_CHECKOUT:?Set NAUTILUS_CHECKOUT to a NautilusTrader checkout}
revision=$(git -C "$checkout" rev-parse --verify "${NAUTILUS_REVISION:-HEAD}^{commit}")
name=nt_outage_observer
source_dir="$here/.build/source"

rm -rf "$here/.build/source"
mkdir -p "$source_dir" "$here/.build/bin"
# `tar -m` dates the files now, so Cargo rebuilds after a change to an older revision
git -C "$checkout" archive "$revision" | tar -x -m -C "$source_dir"
cp -R "$here/observer" "$source_dir/crates/adapters/interactive_brokers/examples/$name"

echo "Building the observer from NautilusTrader $revision"
cd "$source_dir"
export CARGO_TARGET_DIR="$here/.build/cargo"
export CARGO_BUILD_WARNINGS=warn CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
package=(--locked -p nautilus-interactive-brokers --features examples --example "$name")
if [[ ${1:-} == --test ]]; then
    cargo test "${package[@]}"
fi
cargo build "${package[@]}"
install -m 755 "$CARGO_TARGET_DIR/debug/examples/$name" "$here/.build/bin/$name"
