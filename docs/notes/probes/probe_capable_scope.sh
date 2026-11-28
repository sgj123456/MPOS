#!/bin/sh
# The namespaces and the capability tables, one binary - see
# probe_capable_scope.c for what each call is asking and which of Linux's
# capability shapes it belongs to.
#
#   sh probe_capable_scope.sh
#
# `--map-root-user` is what makes the caller uid 0 inside: the map is written
# by the unaided `unshare` itself, which is the whole trick the userns rung
# rests on.
set -u
cd "$(dirname "$0")" || exit 1
cc -O0 -o probe_capable_scope probe_capable_scope.c || exit 1

rm -rf /tmp/probe_capable_scope /tmp/probe_capable_scope_owner0600
# A file the *unprivileged* user owns, mode 0600: the owner-read and
# DAC_OVERRIDE fixture. Which of the two answers it gets depends on whether the
# caller's stored uid is the owner's or is a mapped root - see the probe.
install -m 0600 /dev/null /tmp/probe_capable_scope_owner0600

echo "########## initial user namespace, unprivileged ##########"
./probe_capable_scope

echo
echo "########## inside a user namespace (uid 0 there) ##########"
unshare --user --map-root-user ./probe_capable_scope

echo
echo "########## inside a user namespace *and* a network namespace ##########"
unshare --user --map-root-user --net ./probe_capable_scope

echo
echo "########## as root, inside a user namespace with uid 0 mapped to 0 ##########"
sudo unshare --user --map-users=0,0,1 --map-groups=0,0,1 "$(pwd)/probe_capable_scope"

echo
echo "########## as root: is it root, or is it CAP_DAC_OVERRIDE? ##########"
sudo ./probe_capable_scope dac

echo
echo "########## the owner-shaped rules: which capability, not which uid ##########"
sudo ./probe_capable_scope own

echo
echo "########## the object's-namespace shape: setns ##########"
./probe_capable_scope setns

rm -rf /tmp/probe_capable_scope /tmp/probe_capable_scope_owner0600
