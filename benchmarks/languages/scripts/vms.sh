#!/bin/sh
# All microVM scenarios, one after the other, about 90 minutes. $PREFIX: put in front of every step (a lock, for example);
# a step that exits with 75 (busy) is tried again.
cd "$(dirname "$0")"
step() { while :; do echo "== $(date +%T) $*"; $PREFIX ./vm.sh "$@"; [ $? = 75 ] || break; done; }
step cold -runs 9
step cold -runs 8 -first 10
step cold -runs 8 -first 18
step restore -runs 25
step small -runs 10
step small -runs 10 -first 11
export DELAY=20ms
step cold -runs 9 -tag " (20 ms round trip)"
step cold -runs 8 -first 10 -tag " (20 ms round trip)"
step cold -runs 8 -first 18 -tag " (20 ms round trip)"
unset DELAY
for r in 1 2 3; do step idle -runs 1 -first $r; done
for r in 1 2; do step busy -runs 1 -first $r; done
for r in 1 2; do step outage -runs 1 -first $r; done
echo "== $(date +%T) done"
