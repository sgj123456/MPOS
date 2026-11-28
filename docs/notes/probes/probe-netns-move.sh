#!/bin/sh
# Host probe: what Linux does when a device is moved between network
# namespaces. Uses a throwaway veth pair and never touches a real NIC.
#
# The questions: does the device keep its name, its addresses and its routes?
# Is it UP or DOWN on the other side? Does its ifindex change? What errno does
# a target pid that names no task give?
set -u

cleanup() {
    [ -n "${TARGET:-}" ] && kill "$TARGET" 2>/dev/null
    ip link del mvA 2>/dev/null
    wait 2>/dev/null
}
trap cleanup EXIT

ip link add name mvA type veth peer name mvB || { echo "no veth"; exit 1; }
ip addr add 10.9.0.1/24 dev mvB
ip link set mvB up
sleep 0.2

echo "=== before: the device in the namespace it was made in ==="
ip -o -d link show mvB
echo "-- addr --"; ip -o addr show dev mvB
echo "-- route --"; ip route show
BEFORE=$(ip -o link show mvB | cut -d: -f1)
echo "-- ifindex before: $BEFORE"

# A netns of its own, held open by one sleeping process.
unshare -n sleep 30 &
TARGET=$!
sleep 0.5

echo
echo "=== the move ==="
ip link set mvB netns "$TARGET"
echo "rc=$? (target pid $TARGET)"
ip link set mvB netns 999999 2>&1 | head -2
echo "rc for a pid that names no task: $?"

echo
echo "=== after: the namespace it left ==="
ip -o link show
echo "-- addr --"; ip -o addr show
echo "-- route --"; ip route show

echo
echo "=== after: the namespace it entered ==="
nsenter -t "$TARGET" -n ip -o -d link show
echo "-- addr --"; nsenter -t "$TARGET" -n ip -o addr show
echo "-- route --"; nsenter -t "$TARGET" -n ip route show

echo
echo "=== and back again, by naming pid 1 ==="
nsenter -t "$TARGET" -n ip link set mvB netns 1
echo "rc=$?"
ip -o -d link show mvB
ip -o addr show dev mvB
