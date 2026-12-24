#!/bin/sh
# build.sh <x86_64|aarch64> <output>. Needs zig, CA (PEM).
set -e
cd "$(dirname "$0")"; W=$PWD; cp "$CA" ca.pem; trap 'rm -f "$W/ca.pem"' EXIT
zig build-exe main.zig -target "$1-linux" -O "${MODE:-ReleaseSmall}" -fstrip -fsingle-threaded -fno-unwind-tables --name sandboxagent -femit-bin="$2"
rm -f "$2.o"
