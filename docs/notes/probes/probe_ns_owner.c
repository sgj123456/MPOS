// Whose namespace does the object's capability check ask?
//
// `docs/uapi/` §5.2 names three scopes this kernel's one word cannot express.
// The DAC half is landed; what is left is the *object's* namespace:
//
//   * `setns` asks `ns_capable(ns->user_ns, CAP_SYS_ADMIN)` - the namespace
//     being **joined** - and the check runs before the "already in it" no-op;
//   * `AF_PACKET` asks `ns_capable(sock_net(sk)->user_ns, CAP_NET_RAW)` - the
//     **network** namespace's owner - which is why a bare user namespace is
//     refused and one made *with* `CLONE_NEWNET` is not.
//
// Both were measured once (`.workbuddy/probe_capable_scope.c`, its `setns`
// mode) from the refusing side only. This probe measures **both** sides of
// each: refused for want of the capability *over that object*, and served when
// the object's owner is a namespace the caller holds the capability in. It
// also measures the shape the two raise that nothing has measured yet -
// joining a **user** namespace, whose owner is its parent - from the three
// places a caller can stand relative to one (outside it, beside it, inside the
// one below it).
//
//   cc -O0 -o probe_ns_owner probe_ns_owner.c && sudo ./probe_ns_owner
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static void row(const char *what, long rc) {
    int e = errno;
    if (rc == 0) {
        printf("  %-56s -> 0\n", what);
    } else {
        printf("  %-56s -> -1 errno %d (%s)\n", what, e, strerror(e));
    }
}

/// One namespace descriptor, by the holder's pid.
static int ns_fd(pid_t pid, const char *kind) {
    char path[64];
    snprintf(path, sizeof path, "/proc/%d/ns/%s", pid, kind);
    return open(path, O_RDONLY);
}

/// Enter a fresh user namespace and give root its name back inside it.
///
/// `0 0 1` is a legal line for this probe's caller (root outside), and the
/// three writes are in Linux's forced order: `setgroups=deny` before the gid
/// map. Without them every row below would be measuring an unmapped uid.
static void enter_userns(void) {
    if (syscall(SYS_unshare, CLONE_NEWUSER) != 0) {
        row("unshare(CLONE_NEWUSER)", -1);
        return;
    }
    int sg = open("/proc/self/setgroups", O_WRONLY);
    if (sg >= 0) {
        ssize_t n = write(sg, "deny", 4);
        (void)n;
        close(sg);
    }
    int uid = open("/proc/self/uid_map", O_WRONLY);
    if (uid >= 0) {
        ssize_t n = write(uid, "0 0 1\n", 6);
        (void)n;
        close(uid);
    }
    int gid = open("/proc/self/gid_map", O_WRONLY);
    if (gid >= 0) {
        ssize_t n = write(gid, "0 0 1\n", 6);
        (void)n;
        close(gid);
    }
}

/// The body of a *parked* child: it makes the namespace the parent wants to
/// join, says so down the wire, and leaves when the parent says so. A
/// namespace with no holder is not joinable, so the parking is the fixture.
typedef void (*body_fn)(int wire);

static pid_t parked(body_fn body, int *wire_out) {
    int p[2];
    if (pipe(p) != 0) return -1;
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        close(p[0]);
        body(p[1]);
        fflush(stdout);
        _exit(0);
    }
    close(p[1]);
    char c = 0;
    ssize_t n = read(p[0], &c, 1);
    (void)n;
    *wire_out = p[0];
    return pid;
}

static void release(pid_t pid, int wire) {
    char c = 'q';
    ssize_t n = write(wire, &c, 1);
    (void)n;
    int status = 0;
    waitpid(pid, &status, 0);
    close(wire);
}

/// Say "I am in place" and wait to be let go.
static void in_place(int wire) {
    char c = 0;
    ssize_t n = write(wire, "r", 1);
    (void)n;
    n = read(wire, &c, 1);
    (void)n;
}

static void body_userns(int wire) {
    enter_userns();
    in_place(wire);
}

static void body_mntns(int wire) {
    if (syscall(SYS_unshare, CLONE_NEWNS) != 0) {
        row("  the holder's unshare(CLONE_NEWNS)", -1);
    }
    in_place(wire);
}

/// Run `body` in a forked child that has entered a fresh user namespace, so
/// the rows it prints are measured from inside one.
static void in_a_user_ns(void (*body)(void)) {
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        enter_userns();
        body();
        fflush(stdout);
        _exit(0);
    }
    int status = 0;
    waitpid(pid, &status, 0);
}

/// The refusing side, and the shape that proves the check comes *before* the
/// "already in it" no-op: the descriptor names the namespace the caller is
/// standing in, so a no-op first would answer 0.
static void setns_mnt_refused(void) {
    int mnt = ns_fd(getpid(), "mnt");
    enter_userns();
    if (mnt < 0) {
        row("open my own mount namespace", -1);
        return;
    }
    row("setns(the mnt ns I am standing in, CLONE_NEWNS)",
        syscall(SYS_setns, mnt, CLONE_NEWNS));
    row("setns(the same descriptor, 0)", syscall(SYS_setns, mnt, 0));
}

/// The serving side: a mount namespace made *inside* the caller's own user
/// namespace, so its owner is that namespace.
static void setns_mnt_served(void) {
    enter_userns();
    int wire = -1;
    pid_t holder = parked(body_mntns, &wire);
    if (holder < 0) {
        row("fork a holder for a mount namespace", -1);
        return;
    }
    int fd = ns_fd(holder, "mnt");
    if (fd < 0) {
        row("open the holder's mount namespace", -1);
    } else {
        row("setns(a mnt ns made inside my own user ns)",
            syscall(SYS_setns, fd, CLONE_NEWNS));
        close(fd);
    }
    release(holder, wire);
}

/// `setns` against a **user** namespace, whose owner is its parent.
static void setns_user(void) {
    // (a) From the initial namespace: joining a child user namespace.
    {
        printf("--- setns(CLONE_NEWUSER): from the machine's own namespace ---\n");
        fflush(stdout);
        pid_t pid = fork();
        if (pid == 0) {
            int wire = -1;
            pid_t child = parked(body_userns, &wire);
            int fd = ns_fd(child, "user");
            if (fd < 0) {
                row("open the child's user namespace", -1);
            } else {
                row("setns(a child user ns, CLONE_NEWUSER)",
                    syscall(SYS_setns, fd, CLONE_NEWUSER));
                close(fd);
            }
            release(child, wire);
            fflush(stdout);
            _exit(0);
        }
        int status = 0;
        waitpid(pid, &status, 0);
    }

    // (b) From inside a user namespace: joining a *sibling* of it - both are
    // children of the initial one, and neither owns the other.
    {
        printf("--- setns(CLONE_NEWUSER): a sibling, from inside one ---\n");
        int wire = -1;
        pid_t sibling = parked(body_userns, &wire);
        if (sibling < 0) {
            row("fork a sibling user namespace", -1);
            return;
        }
        int fd = ns_fd(sibling, "user");
        fflush(stdout);
        pid_t pid = fork();
        if (pid == 0) {
            enter_userns();
            if (fd < 0) {
                row("open the sibling's user namespace", -1);
            } else {
                row("setns(a sibling user ns, CLONE_NEWUSER)",
                    syscall(SYS_setns, fd, CLONE_NEWUSER));
            }
            fflush(stdout);
            _exit(0);
        }
        int status = 0;
        waitpid(pid, &status, 0);
        if (fd >= 0) close(fd);
        release(sibling, wire);
    }

    // (c) From inside a user namespace: joining one made *inside* it, which is
    // the shape a container runtime's second level is.
    {
        printf("--- setns(CLONE_NEWUSER): one made inside my own ---\n");
        fflush(stdout);
        pid_t pid = fork();
        if (pid == 0) {
            enter_userns();
            int wire = -1;
            pid_t child = parked(body_userns, &wire);
            int fd = ns_fd(child, "user");
            if (fd < 0) {
                row("open the child's user namespace", -1);
            } else {
                row("setns(a user ns made inside my own, CLONE_NEWUSER)",
                    syscall(SYS_setns, fd, CLONE_NEWUSER));
                close(fd);
            }
            release(child, wire);
            fflush(stdout);
            _exit(0);
        }
        int status = 0;
        waitpid(pid, &status, 0);
    }

    // (d) The two no-ops, and the order between them: the user namespace the
    // caller is already in, and the one it came from.
    {
        printf("--- setns(CLONE_NEWUSER): the one I am in, and the one above ---\n");
        fflush(stdout);
        pid_t pid = fork();
        if (pid == 0) {
            int parent_ns = ns_fd(getpid(), "user");
            enter_userns();
            int own = ns_fd(getpid(), "user");
            if (own >= 0) {
                row("setns(the user ns I am in, CLONE_NEWUSER)",
                    syscall(SYS_setns, own, CLONE_NEWUSER));
                close(own);
            }
            if (parent_ns >= 0) {
                row("setns(the user ns I came from, CLONE_NEWUSER)",
                    syscall(SYS_setns, parent_ns, CLONE_NEWUSER));
                close(parent_ns);
            }
            fflush(stdout);
            _exit(0);
        }
        int status = 0;
        waitpid(pid, &status, 0);
    }
}

/// `AF_PACKET`, whose namespace is the *network* one.
static void packet(void) {
    printf("--- AF_PACKET: the network namespace's owner ---\n");
    int s = socket(AF_PACKET, SOCK_RAW, 0);
    row("the machine's own namespace: socket(AF_PACKET, SOCK_RAW)", s < 0 ? -1 : 0);
    if (s >= 0) close(s);
}

static void packet_bare(void) {
    int a = socket(AF_PACKET, SOCK_RAW, 0);
    row("a bare user ns: socket(AF_PACKET, SOCK_RAW)", a < 0 ? -1 : 0);
    if (a >= 0) close(a);
    int d = socket(AF_PACKET, SOCK_DGRAM, 0);
    row("a bare user ns: socket(AF_PACKET, SOCK_DGRAM)", d < 0 ? -1 : 0);
    if (d >= 0) close(d);
}

static void packet_own_net(void) {
    row("  unshare(CLONE_NEWNET) inside my own user ns",
        syscall(SYS_unshare, CLONE_NEWNET));
    int a = socket(AF_PACKET, SOCK_RAW, 0);
    row("a user ns that made its own net ns: SOCK_RAW", a < 0 ? -1 : 0);
    if (a >= 0) close(a);
}

int main(void) {
    printf("=== probe_ns_owner: uid %d ===\n", getuid());

    printf("--- setns(CLONE_NEWNS): the mount namespace being joined ---\n");
    // The control: a root caller in the machine's own namespace, joining a
    // mount namespace the machine owns.
    {
        int wire = -1;
        pid_t holder = parked(body_mntns, &wire);
        int fd = ns_fd(holder, "mnt");
        row("the machine's own ns: setns(a mnt ns it owns, CLONE_NEWNS)",
            syscall(SYS_setns, fd, CLONE_NEWNS));
        if (fd >= 0) close(fd);
        release(holder, wire);
    }
    in_a_user_ns(setns_mnt_refused);
    in_a_user_ns(setns_mnt_served);

    setns_user();

    packet();
    in_a_user_ns(packet_bare);
    in_a_user_ns(packet_own_net);
    return 0;
}
