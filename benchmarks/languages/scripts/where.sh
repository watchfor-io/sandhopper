#!/bin/sh
# Does the binary start and deliver a batch there? Containers (rootless podman, only images already present) and, for
# arm64, qemu-user. Output: $OUT/where.csv. This says "works", never "how fast".
cd "$(dirname "$0")/.."
rm -f "$OUT/where.csv"
"$OUT/bench" serve 127.0.0.1:28443 > "$OUT/work/serve.log" 2>&1 & S=$!
trap 'kill $S' EXIT
sleep 0.5
E="-e WATCHFOR_CHECK=1 -e WATCHFOR_URL=https://ingest.lab -e WATCHFOR_ADDR=127.0.0.1:28443 -e WATCHFOR_TOKEN=made-up-token -e WATCHFOR_ID=box"
P="podman run --rm --pull=never --network=host $E"
note() { # name, language, exit code, output
	n=$(printf '%s' "$4" | grep -o '"m":' | wc -l); [ "$3" = 0 ] && [ "$n" -ge 15 ] && r=works || r=FAILS
	printf '"%s",%s,%s,%s metrics,"%s"\n' "$1" "$2" "$r" "$n" "$([ $r = works ] || printf '%s' "$4" | tr '\n"' ' _' | tail -c 200)" | tee -a "$OUT/where.csv"
}
in_() { # name, image, podman options
	N=$1 I=$2; shift 2
	podman image exists "$I" || { echo "$N,-,not tested,no image,"; return; }
	for l in go c rust zig; do o=$($P "$@" -v "$OUT/bin/$l:/agent:ro" --entrypoint=/agent "$I" 2>&1); note "$N" $l $? "$o"; done
}
in_ "Debian 12 container (glibc)" "${DEBIAN:-docker.io/library/node:24-bookworm-slim}"
in_ "Ubuntu 20.04 container (old userland)" "${UBUNTU:-docker.io/clickhouse/clickhouse-server:24.3.2.23}"
in_ "Alpine container (musl)" "${ALPINE:-docker.io/library/redis:7-alpine}"
in_ "scratch-like container (no shell)" "${SCRATCH:-docker.io/library/nats:2.10}"
A="${ALPINE:-docker.io/library/redis:7-alpine}"
in_ "read-only root, user 12345, no capabilities" "$A" --read-only --read-only-tmpfs=false --user 12345:12345 --cap-drop=all --security-opt=no-new-privileges
in_ "no /etc/ssl" "$A" --tmpfs /etc/ssl:ro
in_ "container limited to 16 MB and 8 processes" "$A" --memory=16m --pids-limit=8
V="WATCHFOR_CHECK=1 WATCHFOR_URL=https://ingest.lab WATCHFOR_ADDR=127.0.0.1:28443 WATCHFOR_TOKEN=made-up-token WATCHFOR_ID=box"
for l in go c rust zig; do # a mount namespace of its own (unshare -m: podman unshare alone would share it with podman) where both are empty; 17 metrics are expected
	o=$(podman unshare unshare -m sh -c 'mount -t tmpfs t /sys/fs/cgroup && mount -t tmpfs t /proc/pressure && exec env -i "$@"' x $V "$OUT/bin/$l" 2>&1); note "no /sys/fs/cgroup, no /proc/pressure" $l $? "$o"
done
for l in go c rust zig; do
	o=$(env -i WATCHFOR_CHECK=1 WATCHFOR_URL=https://ingest.lab WATCHFOR_ADDR=127.0.0.1:28443 WATCHFOR_TOKEN=made-up-token WATCHFOR_ID=box "$QEMU_ARM64" "$OUT/arm64/$l" 2>&1); note "arm64 (qemu-user)" $l $? "$o"
done
for l in go c rust zig; do for a in bin arm64; do echo "$a/$l: $(file -b "$OUT/$a/$l" | cut -d, -f1-4,5-6) | ldd: $(ldd "$OUT/$a/$l" 2>&1 | tr -s '\t\n' ' ')"; done; done
