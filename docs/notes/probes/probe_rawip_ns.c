// Does the AF_INET raw-socket door ask the *network* namespace's owner, the
// way AF_PACKET does?
//
// `docs/uapi/` §5.1 item 42 closed the two object-shaped scopes §15.56 named:
// `setns` asks the namespace being joined, `AF_PACKET` asks the network
// namespace the socket is opened in (`ns_capable(sock_net(sk)->user_ns,
// CAP_NET_RAW)`). `docs/uapi/` §4.1's `socket` row records the *third* raw door
// - AF_INET's `SOCK_RAW` - as asking "the caller's effective set, like the
// namespace gates (§15.18)", which is a claim about whose namespace that
// question is asked of.
//
// The rows below separate the two answers a caller can be given, the same way
// `.workbuddy/probe_ns_owner.c` does for AF_PACKET:
//
//   * the machine's root: a control, served either way;
//   * inside a *bare* user namespace, holding the whole set in it: the caller's
//     own set says yes, the machine's network namespace (whose owner is the
//     initial one) says `EPERM`;
//   * the same caller after a network namespace of its own: both answers say
//     yes again, so a refusal in the row above cannot be read as "a user
//     namespace cannot have raw sockets".
//
//   cc -O0 -o probe_rawip_ns probe_rawip_ns.c && sudo ./probe_rawip_ns
#define _GNU_SOURCE
#include <errno.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#include <linux/if_packet.h>
#include <linux/if_ether.h>

static void row(const char *what, long rc) {
    int e = errno;
    if (rc >= 0) {
        printf("  %-62s -> %ld\n", what, rc);
    } else {
        printf("  %-62s -> -1 errno %d (%s)\n", what, e, strerror(e));
    }
}

/// A raw IP socket, the door `ping` and a DHCP client take.
static long raw_ip(void) {
    return socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
}

/// The door §5.1 item 42 landed, for comparison in the same process.
static long packet(void) {
    return socket(AF_PACKET, SOCK_DGRAM, htons(ETH_P_ALL));
}

/// Answer the three rows from inside a fresh user namespace, and leave.
static void inside_a_user_ns(void) {
    if (syscall(SYS_unshare, CLONE_NEWUSER) != 0) {
        row("unshare(CLONE_NEWUSER) in the child", -1);
        _exit(0);
    }
    long a = raw_ip();
    row("a bare user ns: socket(AF_INET, SOCK_RAW, IPPROTO_ICMP)", a);
    if (a >= 0)
        close(a);
    long p = packet();
    row("a bare user ns: socket(AF_PACKET, SOCK_DGRAM)", p);
    if (p >= 0)
        close(p);
    if (syscall(SYS_unshare, CLONE_NEWNET) != 0) {
        row("  unshare(CLONE_NEWNET) inside the same ns", -1);
        _exit(0);
    }
    long b = raw_ip();
    row("a user ns with its own net ns: same raw socket", b);
    if (b >= 0)
        close(b);
    long q = packet();
    row("a user ns with its own net ns: same packet socket", q);
    if (q >= 0)
        close(q);
    _exit(0);
}

int main(void) {
    /// `_exit` in the child would discard a buffered row, so stdout is unbuffered.
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("=== probe_rawip_ns: uid %d ===\n", getuid());
    printf("--- the machine's own namespaces ---\n");
    fflush(stdout);
    long s = raw_ip();
    row("the machine's root: socket(AF_INET, SOCK_RAW, IPPROTO_ICMP)", s);
    if (s >= 0)
        close(s);
    int p[2];
    if (pipe(p) != 0)
        return 1;
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        close(p[0]);
        fflush(stdout);
        inside_a_user_ns();
    }
    close(p[1]);
    int status = 0;
    waitpid(pid, &status, 0);
    printf("--- done (child exit %d) ---\n", WIFEXITED(status) ? WEXITSTATUS(status) : -1);
    return 0;
}
