#!/usr/bin/env bash
# Makes the network of the scenarios `far` and `far-blocked`, for run.sh: delays and losses on the loopback
# interface of a network namespace, where everything runs.
set -euo pipefail
control=20000 relay=20005 loss="${LOSS:-2%}"

ip link set lo up
echo 0 >/proc/sys/net/ipv4/ip_unprivileged_port_start
# The emulator's name for this computer, so that what the map of relays says is right on both sides.
ip addr add 10.0.2.2/32 dev lo
# The addresses of the official client: those of bridges for containers, which nobody else can reach, and
# at last the one in the same network.
for n in {17..23}; do ip link add "br$n" type dummy; ip addr add "172.$n.0.1/16" dev "br$n"; ip link set "br$n" up; done
ip link add lan type dummy; ip addr add 192.168.1.50/24 dev lan; ip link set lan up

# In the same network as the emulated device, where nobody answers: a computer that was turned off.
if [[ "$1" == far*-asleep ]]; then ip link add gone type dummy; ip addr add 10.0.2.77/32 dev gone; ip link set gone up; fi

# What does not match any filter is between programs that run on the same computer.
tc qdisc add dev lo root handle 1: prio bands 6 priomap 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0
tc qdisc add dev lo parent 1:2 netem limit 10000 delay 100ms loss "$loss"
tc qdisc add dev lo parent 1:3 netem limit 10000 delay 4ms loss "$loss"
tc qdisc add dev lo parent 1:4 netem loss 100%
filter() { tc filter add dev lo parent 1: protocol ip prio "$1" u32 "${@:3}" flowid "1:$2"; }
for side in sport dport; do
  filter 1 2 match ip protocol 6 0xff match ip "$side" "$control" 0xffff
  filter 1 3 match ip protocol 6 0xff match ip "$side" "$relay" 0xffff
  # The servers of regions.py: STUN, which is as slow as it should be by itself,
  filter 1 3 match ip protocol 17 0xff match ip "$side" 19968 0xffe0
  # and the time.
  filter 1 3 match ip protocol 17 0xff match ip "$side" 123 0xffff
done
filter 2 4 match ip protocol 17 0xff match ip dst 172.16.0.0/12
if [[ "$1" == far-blocked* ]]; then filter 3 4 match ip protocol 17 0xff
else filter 3 3 match ip protocol 17 0xff; fi
# PACKETS=FILE: writes down every packet, to see what took how long.
if [[ -n "${PACKETS:-}" ]]; then python3 -I "$(dirname "$0")/packets.py" >"$PACKETS.$1" & fi
