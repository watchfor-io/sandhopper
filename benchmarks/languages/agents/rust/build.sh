#!/bin/sh
# build.sh <x86_64|aarch64> <output>. Needs cargo with the musl targets, CA (PEM), and a C compiler for ring: here zig cc.
set -e
cd "$(dirname "$0")"; W=$PWD; cp "$CA" src/ca.pem; trap 'rm -f "$W/src/ca.pem"' EXIT
for a in x86_64 aarch64; do
	export CC_${a}_unknown_linux_musl="$W/zcc-$a" AR_${a}_unknown_linux_musl="$W/zar"
done
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$W/target}"
cargo build --release --locked --offline --target "$1-unknown-linux-musl"
cp "$CARGO_TARGET_DIR/$1-unknown-linux-musl/release/sandboxagent" "$2"
