#!/usr/bin/env bash
# Invoked from web-link.sh after entering the isolated network.
set -euo pipefail
[[ $(id -u) == 0 && $(awk 'NR==1 {print $3}' /proc/self/uid_map) == 1 ]]
grep -Fq '10.21.53.1/24' <<< "$(ip -4 -o addr show ace-test)"
[[ $(cat /proc/sys/net/ipv4/ip_forward) == 1 ]] || { echo "Need routing within the test namespace"; exit 1; }
# The parent removes its temporary home after both suites. Do not share
# a browser profile or host database between the automatic and pinned runs.
HOME=$(mktemp -d "$HOME/lan.XXXXXXXX")
export HOME
unshare --net -- sleep 240 & host=$!
unshare --net -- sleep 240 & phone=$!
trap 'kill "$host" "$phone" 2>/dev/null || true; wait "$host" "$phone" 2>/dev/null || true' EXIT
sleep .25
for n in 1 2; do
  if (( n == 1 )); then pid=$host; else pid=$phone; fi
  ip link add "route$n" type veth peer name eth0 netns "$pid"
  ip addr add "192.168.$n.1/24" dev "route$n"
  ip link set "route$n" up
  nsenter -t "$pid" -n -- ip link set lo up
  # Avoid a new IPv6 link-local address interrupting the first navigation
  # in this IPv4-only fixture while Chromium is starting.
  nsenter -t "$pid" -n -- ip link set dev eth0 addrgenmode none
  nsenter -t "$pid" -n -- ip link set eth0 up
  nsenter -t "$pid" -n -- ip addr add "192.168.$n.2/24" dev eth0
  nsenter -t "$pid" -n -- ip route add default via "192.168.$n.1"
done
# More low-sorted addresses than the host's candidate cap. The default
# route uses eth0 and Wi-Fi will be the second non-container network.
for (( i=1; i<=16; i++ )); do
  nsenter -t "$host" -n -- ip link add "br-test$i" type dummy
  nsenter -t "$host" -n -- ip addr add "172.20.$i.1/24" dev "br-test$i"
  nsenter -t "$host" -n -- ip link set "br-test$i" up
done
# A separate point-to-point Ethernet segment represents the common Wi-Fi.
# Start with this link down. The two routed networks remain reachable.
ip link add wlan0 netns "$host" type veth peer name wlan0 netns "$phone"
nsenter -t "$host" -n -- ip addr add 192.168.7.2/24 dev wlan0
nsenter -t "$phone" -n -- ip addr add 192.168.7.3/24 dev wlan0
nsenter -t "$phone" -n -- ping -q -c 2 -W 1 192.168.1.2 >/dev/null
printf '#!/bin/bash\nexec nsenter -t %d -n -- "%s" "$@"\n' "$phone" "${CHROMIUM:-/usr/bin/chromium}" > "$HOME/mobile"
chmod 700 "$HOME/mobile"
HOST_NS=$host PHONE_NS=$phone node tests/web-link-lan.cjs "$@"
