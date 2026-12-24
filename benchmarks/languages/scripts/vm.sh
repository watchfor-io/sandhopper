#!/bin/sh
# vm.sh <bench arguments…>: a scenario in microVMs, in a scope of its own (for the CPU limit) and a private network.
exec systemd-run --user --scope --unit="bench-$$" -q -p MemoryMax=${MAX:-8G} -p MemorySwapMax=0 -p CPUWeight=100 -p Delegate=yes -- "$(dirname "$0")/ns.sh" "$OUT/bench" "$@"
