#!/usr/bin/env python3
"""Second netlink probe: is IFLA_NET_NS_PID even being read?

The first probe got rc=0 for three requests that ought to fail (a pid naming no
task, `lo`, and the namespace the device is already in). Either Linux really
answers 0, or the attribute is not reaching the handler. Decide it with a move
that must succeed: a live child in a namespace of its own.
"""
import os
import socket
import struct
import subprocess
import sys
import time

RTM_NEWLINK = 16
RTM_SETLINK = 19
NLM_F_REQUEST = 0x01
NLM_F_ACK = 0x04
IFLA_NET_NS_PID = 19  # /usr/include/linux/if_link.h, printed by .workbuddy/probe-ifla.c


def nlmsg(ty, flags, body):
    return struct.pack("<IHHII", 16 + len(body), ty, flags, 1, 0) + body + b"\0" * (-len(body) % 4)


def attr(ty, value):
    return struct.pack("<HH", 4 + len(value), ty) + value + b"\0" * (-len(value) % 4)


def ifinfomsg(index):
    return struct.pack("<BBHiII", 0, 0, 1, index, 0, 0)


def send(index, body, ty=RTM_SETLINK):
    s = socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, 0)
    s.bind((0, 0))
    s.send(nlmsg(ty, NLM_F_REQUEST | NLM_F_ACK, body))
    data = s.recv(65536)
    s.close()
    (length, ty, _f, _s, _p) = struct.unpack("<IHHII", data[:16])
    err = struct.unpack("<i", data[16:20])[0] if ty == 2 else None
    return ty, err, data[:24].hex()


def main():
    subprocess.run("ip link add name mvA type veth peer name mvB", shell=True)
    subprocess.run("ip addr add 10.9.0.1/24 dev mvB", shell=True)
    subprocess.run("ip link set mvB up", shell=True)
    idx = int(subprocess.run("ip -o link show mvB", shell=True, capture_output=True, text=True).stdout.split(":")[0])
    print(f"mvB ifindex={idx}")

    # A live child in a netns of its own.
    child = subprocess.Popen(["unshare", "-n", "sleep", "25"])
    time.sleep(0.6)

    for ty, label in ((RTM_NEWLINK, "RTM_NEWLINK"), (RTM_SETLINK, "RTM_SETLINK")):
        print(f"-- move to that child's namespace, {label} --")
        print("   ", send(idx, ifinfomsg(idx) + attr(IFLA_NET_NS_PID, struct.pack("<I", child.pid)), ty))
        left = subprocess.run("ip -o link show mvB", shell=True, capture_output=True, text=True).stdout.strip()
        print("   gone from here:", not left)
        inside = subprocess.run(f"nsenter -t {child.pid} -n ip -o link show mvB",
                                shell=True, capture_output=True, text=True).stdout.strip()
        print("   inside:", inside[:110])
        if not left:
            subprocess.run(f"nsenter -t {child.pid} -n ip link set mvB netns 1", shell=True)
            print("   back here:", bool(subprocess.run("ip -o link show mvB", shell=True, capture_output=True, text=True).stdout.strip()))
        else:
            print("   (nothing moved; no restore needed)")
    child.kill()

    print("-- lo, into that child's namespace (a different one) --")
    print("   ", send(1, ifinfomsg(1) + attr(IFLA_NET_NS_PID, struct.pack("<I", child.pid))))
    print("   lo still here:", bool(subprocess.run("ip -o link show lo", shell=True, capture_output=True, text=True).stdout.strip()))

    print("-- a pid that names no task --")
    print("   ", send(idx, ifinfomsg(idx) + attr(IFLA_NET_NS_PID, struct.pack("<I", 999999))))
    print("   still here:", bool(subprocess.run("ip -o link show mvB", shell=True, capture_output=True, text=True).stdout.strip()))

    print("-- lo, into the namespace it is already in --")
    print("   ", send(1, ifinfomsg(1) + attr(IFLA_NET_NS_PID, struct.pack("<I", os.getpid()))))

    print("-- lo, into that dead pid's namespace --")
    print("   ", send(1, ifinfomsg(1) + attr(IFLA_NET_NS_PID, struct.pack("<I", 999999))))

    subprocess.run("ip link del mvA", shell=True)
    return 0


sys.exit(main())
