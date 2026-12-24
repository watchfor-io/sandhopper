#!/bin/sh
# Makes the guest's root file system from a public container image (ext4).
# Needs rootless podman, mke2fs, zig. $TODAY: optional, another agent to compare with (its config: $TODAY_CONFIG).
set -e
cd "$(dirname "$0")/.."
BASE=${BASE_IMAGE:-docker.io/library/node@sha256:1e2a191da7ef812346099744c3eabe9206ad21fdde53e9c2f5d2eaa76aeb60e0}
mkdir -p "$OUT/img"
zig cc -target x86_64-linux-musl -Os -s -static -o "$OUT/img/init" guest/init.c
id=$(podman create ${PULL---pull=never} "$BASE" true)
trap 'podman rm "$id" >/dev/null' EXIT
export id OUT TODAY TODAY_CONFIG
podman unshare sh -ec '
R=$OUT/img/root; rm -rf "$R"; mkdir -p "$R"
podman export "$id" | tar -x -C "$R"
mkdir -p "$R/bench"
cp "$OUT/img/init" guest/user.js "$OUT/bin/go" "$OUT/bin/c" "$OUT/bin/rust" "$OUT/bin/zig" "$R/bench/"
printf "127.0.0.1 localhost\n10.77.0.1 ingest.lab\n" > "$R/etc/hosts"
printf "nameserver 10.77.0.1\n" > "$R/etc/resolv.conf"
echo 0123456789abcdef0123456789abcdef > "$R/etc/machine-id"
if [ -n "$TODAY" ]; then
	cp "$TODAY" "$R/bench/today"; mkdir -p "$R/etc/watchfor-agent"; cp "$OUT/pki/ca.pem" "$R/bench/ca.pem"
	cp "$TODAY_CONFIG" "$R/etc/watchfor-agent/agent.yml"; chmod 755 "$R/etc" "$R/etc/watchfor-agent"; chmod 600 "$R/etc/watchfor-agent/agent.yml"
fi
chown -R 0:0 "$R/bench"; chmod 755 "$R/bench" "$R"/bench/*
rm -f "$OUT/img/root.ext4"
mke2fs -q -t ext4 -O ^has_journal -m 0 -d "$R" "$OUT/img/root.ext4" 400M
rm -rf "$R"'
ls -l "$OUT/img"
