#!/bin/sh
# Builds the harness, a private CA and the four agents for both architectures into $OUT.
# Needs: go, zig, cargo with the musl targets, MBEDTLS (unpacked mbedTLS sources), OUT (an empty folder to work in).
set -e
cd "$(dirname "$0")/.."
export CA="$OUT/pki/ca.pem"
mkdir -p "$OUT/bin" "$OUT/arm64" "$OUT/work"
(cd bench && CGO_ENABLED=0 go build -trimpath -o "$OUT/bench" .)
[ -f "$CA" ] || "$OUT/bench" ca
for l in ${LANGS:-go c rust zig}; do
	"agents/$l/build.sh" x86_64 "$OUT/bin/$l"
	"agents/$l/build.sh" aarch64 "$OUT/arm64/$l"
done
ls -l "$OUT/bin" "$OUT/arm64"
