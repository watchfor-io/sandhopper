#!/bin/sh
# build.sh <x86_64|aarch64> <output>. Needs go, CA (PEM).
set -e
cd "$(dirname "$0")"; W=$PWD; cp "$CA" ca.pem; trap 'rm -f "$W/ca.pem"' EXIT
case $1 in x86_64) A=amd64;; aarch64) A=arm64;; esac
CGO_ENABLED=0 GOARCH=$A go build -trimpath -tags netgo,osusergo -ldflags '-s -w' -o "$2" .
