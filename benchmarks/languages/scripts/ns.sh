#!/bin/sh
# ns.sh <command…>: runs it in a private network with eight taps for the microVMs. No root: pasta makes the namespace.
# The host side is 10.77.0.1 for every guest. In a systemd scope of its own it also prepares a cgroup with a quarter
# of one CPU for the "small sandbox" scenario.
C=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)
if mkdir "$C/bench" "$C/slow" 2>/dev/null; then
	echo $$ > "$C/bench/cgroup.procs" && echo +cpu > "$C/cgroup.subtree_control" 2>/dev/null && echo "25000 100000" > "$C/slow/cpu.max" && export SLOW="$C/slow"
fi
exec pasta --config-net -q -t none -u none -T none -U none -- sh -c '
ip addr add 10.77.0.1/32 dev lo
for k in 0 1 2 3 4 5 6 7; do
	ip tuntap add tap$k mode tap; ip addr add 172.16.$k.1/24 dev tap$k; ip link set tap$k up
	[ -z "$DELAY" ] || tc qdisc add dev tap$k root netem delay "$DELAY" limit 20000 || exit 1
done
exec "$@"' ns "$@"
