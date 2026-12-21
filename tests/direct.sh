#!/usr/bin/env bash
# Linux only. Run from repository root, with Playwright on NODE_PATH.
# The in-memory router, firewall and fake public address are all inside
# disposable network namespaces. No packets can leave this topology.
set -euo pipefail
if [[ ${1:-} != --isolated ]]; then
  ACE_ORIGINAL_NET=$(readlink /proc/self/ns/net)
  export ACE_ORIGINAL_NET
  exec unshare --user --map-root-user --net --mount -- bash "$0" --isolated
fi
[[ $(readlink /proc/self/ns/net) != "${ACE_ORIGINAL_NET:?}" ]]
[[ $(ip -o link | cut -d' ' -f2) = lo: ]]
unset ACE_INTERNET ACE_INTERNET_BIND ACE_MESH_IP ACE_HOST ACE_PORT ACE_URL
tmp=$(mktemp -d)
unshare --net sleep 180 & phone=$!
unshare --net sleep 180 & computer=$!
trap 'kill "$phone" "$computer" ${router:-} 2>/dev/null || true; rm -rf "$tmp"' EXIT
sleep .15
connect_network() {
  local device=$1 interface=$2 subnet=$3
  ip link add "$interface" type veth peer name eth0 netns "$device"
  ip link set "$interface" up
  ip addr add "10.$subnet.1.1/24" dev "$interface"
  nsenter -t "$device" -n ip link set lo up
  nsenter -t "$device" -n ip link set eth0 up
  nsenter -t "$device" -n ip addr add "10.$subnet.1.2/24" dev eth0
  nsenter -t "$device" -n ip route add default via "10.$subnet.1.1"
}
connect_network "$phone" cell 34
connect_network "$computer" lan 12
ip link set lo up
ip addr add 192.0.0.9/32 dev lo
sysctl -qw net.ipv4.ip_forward=1
nft -f - <<'RULES'
table ip fake_router {
  set mapped { type ipv4_addr; }
  chain inbound {
    type nat hook prerouting priority dstnat;
    iifname cell ip daddr @mapped tcp dport 48443 dnat to 10.12.1.2:7443
  }
  chain filter {
    type filter hook forward priority filter; policy drop;
    ct status dnat accept
  }
}
RULES
# Minimal TCP NAT-PMP gateway. Only the expected internal port is mapped.
python3 -u - "$tmp" <<'PY' &
import pathlib, socket, struct, subprocess, sys, time
leases = pathlib.Path(sys.argv[1], 'lease')
leases.touch()
sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
sock.bind(('10.12.1.1', 5351))
while True:
    data, addr = sock.recvfrom(1024)
    epoch = int(time.monotonic())
    if data == bytes(2):
        address = '100.72.10.10' if (leases.parent / "carrier-nat").exists() else '192.0.0.9'
        sock.sendto(struct.pack('!BBHI4s', 0, 128, 0, epoch, socket.inet_aton(address)), addr)
    elif data[:2] == bytes([0, 2]):
        _, _, _, port, _, duration = struct.unpack('!BBHHHI', data)
        assert port == 7443
        command = "add" if duration else "delete"
        subprocess.run(["nft", command, "element", "ip", "fake_router", "mapped", "{ 192.0.0.9 }"], check=True)
        with leases.open("a") as f:
            print(command, file=f)
        sock.sendto(struct.pack('!BBHIHHI', 0, 130, 0, epoch, port, 48443, min(duration, 4)), addr)
PY
router=$!
javac --release 11 -d "$tmp" android/src/sh/ace/controller/{DirectTransport,FileDownload}.java tests/{DirectClient,FileDownloadTest}.java
java -Xmx24m -cp "$tmp" sh.ace.controller.FileDownloadTest "$tmp"
unzip -q android/ace-controller.apk 'assets/*' 'res/drawable*/prism.jpg' -d "$tmp"
cp "$tmp"/res/drawable*/prism.jpg "$tmp/assets/ui/"
node tests/direct.cjs "$computer" "$phone" "$tmp"
