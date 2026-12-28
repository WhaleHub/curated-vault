#!/usr/bin/env bash
# The one way to build the deployable wasm, here and in GitHub Actions. Prints its SHA-256.
# The builder's own folders are replaced by neutral names. The official file is the one GitHub Actions
# builds (Linux x86-64); a Mac build of the same source differs by a few bytes.
set -euo pipefail
cd "$(dirname "$0")/.."
RUST=1.91.1
CARGO_DIR=${CARGO_HOME:-$HOME/.cargo}
[[ $(stellar --version | head -1) == "stellar 27.0.0 "* ]] || { echo "needs stellar CLI 27.0.0" >&2; exit 1; }
rustup toolchain install $RUST --profile minimal --target wasm32v1-none >&2
export RUSTFLAGS="--remap-path-prefix=$CARGO_DIR=/cargo --remap-path-prefix=$PWD=/src"
export CARGO_TARGET_DIR=$PWD/target/deploy
cargo "+$RUST" build --locked --release --target wasm32v1-none -p whalehub-curated-vault >&2
mkdir -p dist
stellar contract optimize --wasm "$CARGO_TARGET_DIR/wasm32v1-none/release/whalehub_curated_vault.wasm" --wasm-out dist/whalehub_curated_vault.wasm >&2
cd dist
size=$(wc -c < whalehub_curated_vault.wasm | tr -d ' ')
(( size < 131072 )) || { echo "too big: $size bytes" >&2; exit 1; }
if strings whalehub_curated_vault.wasm | grep -E "/(Users|home)/" >&2; then echo "a private path is in the wasm" >&2; exit 1; fi
{ sha256sum whalehub_curated_vault.wasm 2>/dev/null || shasum -a 256 whalehub_curated_vault.wasm; } | tee whalehub_curated_vault.wasm.sha256
echo "$size bytes" >&2
