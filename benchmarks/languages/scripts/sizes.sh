#!/bin/sh
# Scenario g: sizes, build time with empty caches, lines, packages. Adds rows to $OUT/results.csv.
# TOOLS_<LANG>: folders that hold what the build needs (for the size only).
cd "$(dirname "$0")/.."
export CA="$OUT/pki/ca.pem"
row() { echo "\"file\",\"$1\",\"$2\",1,$3,$(cut -d' ' -f1 /proc/loadavg)" | tee -a "$OUT/results.csv"; }
for l in go c rust zig today; do
	b=$OUT/bin/$l; [ -f "$b" ] || continue
	row $l "size (bytes)" "$(stat -c %s "$b")"
	row $l "gzip -9 (bytes)" "$(gzip -9nc "$b" | wc -c)"
	row $l "zstd -19 (bytes)" "$(zstd -19 -qc "$b" | wc -c)"
	[ $l = today ] || row $l "size arm64 (bytes)" "$(stat -c %s "$OUT/arm64/$l")"
done
row go "lines of code" "$(cat agents/go/*.go | wc -l)"
row c "lines of code" "$(cat agents/c/agent.c agents/c/agent_mbedtls.h | wc -l)"
row rust "lines of code" "$(cat agents/rust/src/*.rs | wc -l)"
row zig "lines of code" "$(cat agents/zig/*.zig | wc -l)"
row go "source (bytes)" "$(cat agents/go/*.go | wc -c)"
row c "source (bytes)" "$(cat agents/c/agent.c agents/c/agent_mbedtls.h | wc -c)"
row rust "source (bytes)" "$(cat agents/rust/src/*.rs | wc -c)"
row zig "source (bytes)" "$(cat agents/zig/*.zig | wc -c)"
row go "third-party packages" 0; row zig "third-party packages" 0; row c "third-party packages" 1
row rust "third-party packages" "$(cd agents/rust && cp "$CA" src/ca.pem && cargo tree --locked --offline -e normal --target x86_64-unknown-linux-musl --prefix none 2>/dev/null | sed 's/ (\*)//' | sort -u | grep -vc sandboxagent; rm -f src/ca.pem)"
for l in go c rust zig; do
	for i in 1 2 3; do
		t=$(mktemp -d "$OUT/work/build.XXXX")
		s=$(date +%s.%N)
		GOCACHE=$t/go ZIG_GLOBAL_CACHE_DIR=$t/zig ZIG_LOCAL_CACHE_DIR=$t/zl CARGO_TARGET_DIR=$t/rust "agents/$l/build.sh" x86_64 "$t/out" >/dev/null 2>&1 || echo "build of $l FAILED"
		e=$(date +%s.%N)
		echo "\"file\",\"$l\",\"build from nothing (s)\",$i,$(echo "$e - $s" | bc),$(cut -d' ' -f1 /proc/loadavg)" | tee -a "$OUT/results.csv"
		[ $i = 1 ] && { cmp -s "$t/out" "$OUT/bin/$l" && echo "$l: the build is repeatable, byte for byte" || echo "$l: another file than before"; }
		chmod -R u+w "$t"; rm -rf "$t"
	done
done
size() { l=$1; shift; row $l "toolchain (MB)" "$(du -scm "$@" | tail -1 | cut -f1)"; }
[ -z "$TOOLS_GO" ] || { size go $TOOLS_GO; size c $TOOLS_C; size rust $TOOLS_RUST; size zig $TOOLS_ZIG; }
