#!/bin/sh
# build.sh <x86_64|aarch64> <output>: mbedTLS + agent, one static file. Needs MBEDTLS (unpacked sources), CA (PEM), zig.
set -e
cd "$(dirname "$0")"; H=$(mktemp -d); trap 'rm -rf "$H"' EXIT
{ echo 'static const unsigned char builtin_ca[] ='; sed 's/.*/"&\\n"/' "$CA"; echo ';'; } > "$H/ca.h"
zig cc -target "$1-linux-musl" ${OPT:--O2} -flto -ffunction-sections -fdata-sections -fno-stack-protector -fno-asynchronous-unwind-tables -fomit-frame-pointer \
	-I. -I"$H" -I"$MBEDTLS/include" -I"$MBEDTLS/library" '-DMBEDTLS_CONFIG_FILE="agent_mbedtls.h"' -Wall -Wextra \
	-static -s -Wl,--gc-sections -o "$2" agent.c "$MBEDTLS"/library/*.c
