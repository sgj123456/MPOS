// Which namespace does a capability check belong to, and what does the check
// actually ask for?
//
// Linux has four shapes, and they answer differently for a task that has
// entered a user namespace (the whole capability set read back in it):
//
//   * `capable(cap)` - `ns_capable(&init_user_ns, cap)`: true only for a
//     credential that never left the initial namespace. `vfs_mknod`'s
//     `CAP_MKNOD` is this one.
//   * `ns_capable(current_user_ns(), cap)` - true for whoever holds the bit in
//     the namespace it is in, so a user-namespace root passes. `chroot`'s
//     `CAP_SYS_CHROOT` and `unshare`'s `CAP_SYS_ADMIN` are these.
//   * `ns_capable(<some object's namespace>, cap)` - the *object's* owner: a
//     network namespace has a user namespace of its own, and `AF_PACKET`'s
//     `CAP_NET_RAW` is asked of that one, which is why a namespace made *with*
//     a network namespace passes where a bare user namespace does not. A mount
//     namespace is the same shape for `setns`.
//   * `capable_wrt_inode_uidgid(idmap, inode, cap)` - the *file's* filesystem's
//     user namespace, and **two** capabilities rather than one: the DAC
//     override table below.
//
// This program makes one call per shape and prints its errno, so the driving
// script can run the same binary in each namespace. Every call is chosen to be
// answerable without side effects: the fixtures are under /tmp, a chroot runs in
// a forked child so the parent's root is untouched, and the reboot magic is
// deliberately invalid so a machine that *does* hold the capability still
// reboots nothing.
//
//   cc -O0 -o probe_capable_scope probe_capable_scope.c
//   ./probe_capable_scope              # the table, in whatever namespace it runs in
//   ./probe_capable_scope setns        # the object's-namespace shape (a mount ns)
//   ./probe_capable_scope dac          # the DAC override table (needs root)
//   ./probe_capable_scope own          # the owner-shaped rules (needs root)
//
// `.workbuddy/probe_capable_scope.sh` runs all four, in the four namespaces and
// as root.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/capability.h>
#include <linux/fs.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#define FIX "/tmp/probe_capable_scope"

static void report(const char *what, long rc) {
    int e = errno;
    if (rc == 0) {
        printf("%-56s -> 0\n", what);
    } else {
        printf("%-56s -> -1 errno %d (%s)\n", what, e, strerror(e));
    }
}

/// The capability words the process actually holds, so a reader can tell
/// "refused without the capability" from "refused *with* it".
static void capabilities(void) {
    FILE *f = fopen("/proc/self/status", "r");
    if (!f) {
        printf("CapEff: (no /proc here)\n");
        return;
    }
    char line[512];
    while (fgets(line, sizeof line, f)) {
        if (!strncmp(line, "CapEff:", 7)) printf("CapEff:%s", line + 7);
    }
    fclose(f);
}

/// `chroot` in a forked child: the call *succeeds* for a user-namespace root,
/// and a parent that chrooted could not make any of the calls after it.
static void chroot_in_child(void) {
    pid_t pid = fork();
    if (pid == 0) {
        errno = 0;
        long rc = syscall(SYS_chroot, FIX "/jail");
        int e = errno;
        if (rc == 0) {
            printf("%-56s -> 0\n", "chroot into an owned directory");
        } else {
            printf("%-56s -> -1 errno %d (%s)\n", "chroot into an owned directory", e,
                   strerror(e));
        }
        fflush(stdout);
        _exit(0);
    }
    int status = 0;
    waitpid(pid, &status, 0);
}

/// The object's-namespace shape, in one process: a namespace descriptor is
/// opened *before* the user namespace is entered (a task inside a bare user
/// namespace cannot open one owned by the initial namespace), and then joined.
///
/// Linux asks `ns_capable(mnt_ns->user_ns, CAP_SYS_ADMIN)` - the namespace
/// *being joined*. It is asked before the "already in it" no-op, which is what
/// makes this measurable with the caller's own descriptor.
static int setns_shape(void) {
    int ns = open("/proc/self/ns/mnt", O_RDONLY);
    if (ns < 0) {
        report("open my own mount namespace", -1);
        return 1;
    }
    printf("%-56s -> 0\n", "open my own mount namespace");
    report("unshare(CLONE_NEWUSER)", syscall(SYS_unshare, CLONE_NEWUSER));
    report("setns(that fd, CLONE_NEWNS) (the ns is the initial one's)",
           syscall(SYS_setns, ns, CLONE_NEWNS));
    return 0;
}

/// The permission question: does a caller pass a node it has no bits on by
/// being *root*, or by holding a capability - and which one?
///
/// Linux's answer is two capabilities, asked of the *file's* filesystem's user
/// namespace (`capable_wrt_inode_uidgid`). `generic_permission` reads:
///
///   * a **directory**: `CAP_DAC_READ_SEARCH` grants everything but a write,
///     `CAP_DAC_OVERRIDE` grants the rest;
///   * a **regular file**: `CAP_DAC_OVERRIDE` grants read and write
///     *unconditionally* - the clause that required some triad to carry the bit
///     went away - and grants execute only where `S_IXUGO` (some execute bit)
///     is set;
///   * and then, for a read on its own, `CAP_DAC_READ_SEARCH`.
///
/// So one word cannot spell it, and neither can one uid: this mode measures the
/// table by dropping each capability from a root caller's effective set and
/// making the same calls. The fixtures are mode `0000` (no bit for anyone) and
/// `0444` (a write nobody may make), so the answer can only come from a
/// capability.
static void dac_row(const char *what, unsigned clear_mask) {
    struct __user_cap_header_struct hdr = {_LINUX_CAPABILITY_VERSION_3, 0};
    struct __user_cap_data_struct data[2] = {{0, 0, 0}, {0, 0, 0}};
    if (syscall(SYS_capget, &hdr, data) != 0) {
        printf("capget failed\n");
        return;
    }
    // Start from the full effective set, then clear what this row asks for.
    data[0].effective = 0xffffffffu & ~clear_mask;
    data[1].effective = 0xffffffffu;
    if (syscall(SYS_capset, &hdr, data) != 0) {
        printf("capset failed for %s\n", what);
        return;
    }
    printf("--- %s (CapEff=%08x) ---\n", what, data[0].effective);
    int fd = open(FIX "/zero0000", O_RDONLY);
    printf("  read  a 0000 file           -> %s\n", fd >= 0 ? "0" : strerror(errno));
    if (fd >= 0) close(fd);
    fd = open(FIX "/read0444", O_WRONLY);
    printf("  write a 0444 file           -> %s\n", fd >= 0 ? "0" : strerror(errno));
    if (fd >= 0) close(fd);
    printf("  access(X_OK) on a 0644 file -> %s\n",
           access(FIX "/exec0644", X_OK) == 0 ? "0" : strerror(errno));
    DIR *listing = opendir(FIX "/dir0000");
    printf("  list  a 0000 directory      -> %s\n", listing ? "0" : strerror(errno));
    if (listing) closedir(listing);
    fd = open(FIX "/dir0000/x", O_RDONLY);
    printf("  read through it             -> %s\n", fd >= 0 ? "0" : strerror(errno));
    if (fd >= 0) close(fd);
    // The compound masks, which are what an `access(2)` caller sends: the
    // execute clause is asked of the *change* of kind, so `R_OK|W_OK` is not
    // the same question as `R_OK|W_OK|X_OK`.
    static const struct {
        const char *what;
        int mask;
    } masks[] = {
        {"R_OK", R_OK}, {"W_OK", W_OK}, {"X_OK", X_OK},
        {"R_OK|W_OK", R_OK | W_OK}, {"R_OK|W_OK|X_OK", R_OK | W_OK | X_OK},
    };
    for (unsigned i = 0; i < sizeof masks / sizeof *masks; i++) {
        printf("  access(%s) on a 0000 file    -> %s\n", masks[i].what,
               access(FIX "/zero0000", masks[i].mask) == 0 ? "0" : strerror(errno));
    }
    printf("  access(X_OK) on a 0700 file -> %s\n",
           access(FIX "/x0700", X_OK) == 0 ? "0" : strerror(errno));
    // The sticky half of the same family: `check_sticky` ends in
    // `capable_wrt_inode_uidgid(dir, CAP_FOWNER)`, so a caller that is neither
    // the file's owner nor the directory's is refused a removal there - unless
    // it holds `CAP_FOWNER`. The directory is `1777` and the file inside it is
    // another user's, so both id arms are somebody else's.
    {
        int probe = open(FIX "/sticky/f", O_CREAT | O_RDONLY, 0644);
        if (probe >= 0) {
            fchown(probe, 1000, 1000);
            close(probe);
        }
        printf("  unlink in a 1777 dir (not mine) -> %s\n",
               unlink(FIX "/sticky/f") == 0 ? "0" : strerror(errno));
        probe = open(FIX "/sticky/f", O_CREAT | O_RDONLY, 0644);
        if (probe >= 0) {
            fchown(probe, 1000, 1000);
            close(probe);
        }
    }
    fd = open(FIX "/zero0000", O_RDWR);
    printf("  open(RDWR) a 0000 file      -> %s\n", fd >= 0 ? "0" : strerror(errno));
    if (fd >= 0) close(fd);
    printf("  (uid %d)\n", getuid());
}

static int dac_shape(void) {
    if (mkdir(FIX, 0777) != 0 && errno != EEXIST) {
        printf("no fixture directory: %s\n", strerror(errno));
        return 1;
    }
    mkdir(FIX "/dir0000", 0777);
    int fd = open(FIX "/dir0000/x", O_CREAT | O_RDONLY, 0644);
    if (fd >= 0) close(fd);
    chmod(FIX "/dir0000", 0000);
    fd = open(FIX "/zero0000", O_CREAT | O_RDONLY, 0644);
    if (fd >= 0) close(fd);
    chmod(FIX "/zero0000", 0000);
    fd = open(FIX "/read0444", O_CREAT | O_RDONLY, 0644);
    if (fd >= 0) close(fd);
    chmod(FIX "/read0444", 0444);
    fd = open(FIX "/exec0644", O_CREAT | O_RDONLY, 0644);
    if (fd >= 0) close(fd);
    fd = open(FIX "/x0700", O_CREAT | O_RDONLY, 0700);
    if (fd >= 0) close(fd);
    chmod(FIX "/x0700", 0700);
    mkdir(FIX "/sticky", 1777);
    chmod(FIX "/sticky", 01777);
    // The *directory* is another user's too: with root owning it, the id arm
    // of `check_sticky` answers and CAP_FOWNER is never reached.
    chown(FIX "/sticky", 1000, 1000);
    int sticky = open(FIX "/sticky/f", O_CREAT | O_RDONLY, 0644);
    if (sticky >= 0) {
        fchown(sticky, 1000, 1000);
        close(sticky);
    }

    printf("=== uid %d, the DAC override table ===\n", getuid());
    dac_row("the whole set", 0);
    dac_row("CAP_DAC_OVERRIDE dropped", 1u << 1);
    dac_row("CAP_DAC_READ_SEARCH dropped", 1u << 2);
    dac_row("both DAC capabilities dropped", (1u << 1) | (1u << 2));
    dac_row("CAP_FOWNER dropped", 1u << 3);
    return 0;
}

// The *owner-shaped* rules: which capability decides, and whether the uid
// decides anything at all.
//
// Four questions, and Linux puts a different capability behind each:
//
//   * `chmod` on a node - `setattr_prepare`'s `inode_owner_or_capable`: the
//     caller's `fsuid` is the node's owner, **or** `CAP_FOWNER`;
//   * `chmod` that *sets* the set-group-id bit - `in_group_or_capable(..,
//     CAP_FSETID)`: a caller outside the node's group loses the bit, and an
//     owner is outside a group it is not in, so uid 0 alone is not enough;
//   * `chown` - `chown_ok`/`chgrp_ok`: `CAP_CHOWN` for a new uid, and for a new
//     gid the owner plus one of its own groups, or `CAP_CHOWN`;
//   * the times - `inode_owner_or_capable`, **or** write permission on the node
//     (`utimes_common`'s second clause, which is why `touch` works on a
//     writable file somebody else owns).
//
// Each row drops capabilities from a *root* caller's effective set, and every
// fixture belongs to uid 1000, so no row can pass on the id arm. The row puts
// the fixtures back while it still holds the whole set - a row without
// `CAP_CHOWN` could not give them back.
#define OWN "/tmp/probe_capable_scope/own"

/// The fixtures, remade fresh: what the last row chmod'ed, chowned or touched.
static void own_fixtures(void) {
    static const struct {
        const char *name;
        mode_t mode;
        uid_t uid;
        gid_t gid;
    } files[] = {
        // Another user's, for the chmod/chown/times rows: the id arm can never
        // answer for these.
        {"other", 0644, 1000, 1000},
        {"other0600", 0600, 1000, 1000},
        {"other0666", 0666, 1000, 1000},
        // The caller's own: the control that shows the *id* arm still answers.
        {"mine", 0644, 0, 0},
        // The caller's own, but in a group the caller is not in: the set-group-id
        // row, where the owner's uid does not save the bit.
        {"minegid", 0644, 0, 3000},
        // The caller's own, in its own group: the group arm's two clauses.
        {"grp", 0644, 0, 0},
        // The bit-dropping question: the caller's own, one in a group it is in
        // and one in a group it is not, both carrying the set-id bits. The
        // `chmod` comes *after* the `chown`, or the `chown` would have killed
        // the bits this fixture exists to have.
        {"bitsmine", 06755, 0, 0},
        {"bitsforeign", 06755, 0, 3000},
    };
    mkdir(FIX, 0777);
    mkdir(OWN, 0777);
    chmod(OWN, 0777);
    for (unsigned i = 0; i < sizeof files / sizeof *files; i++) {
        char path[256];
        snprintf(path, sizeof path, OWN "/%s", files[i].name);
        int fd = open(path, O_CREAT | O_RDWR, files[i].mode);
        if (fd < 0) continue;
        fchown(fd, files[i].uid, files[i].gid);
        fchmod(fd, files[i].mode);
        close(fd);
    }
}

static void times_matrix(void);

static void own_row(const char *what, unsigned clear) {
    struct __user_cap_header_struct hdr = {_LINUX_CAPABILITY_VERSION_3, 0};
    struct __user_cap_data_struct data[2];
    if (syscall(SYS_capget, &hdr, data) != 0) {
        printf("capget failed\n");
        return;
    }
    // The whole set first: only a caller that still has it can put the fixtures
    // back.
    data[0].effective = 0xffffffffu;
    data[1].effective = 0xffffffffu;
    if (syscall(SYS_capset, &hdr, data) != 0) {
        printf("capset (full) failed\n");
        return;
    }
    own_fixtures();
    data[0].effective = 0xffffffffu & ~clear;
    data[1].effective = 0xffffffffu;
    if (syscall(SYS_capset, &hdr, data) != 0) {
        printf("capset failed for %s\n", what);
        return;
    }
    printf("--- %s (CapEff=%08x) ---\n", what, data[0].effective);

    printf("  chmod 0600 on another's 0644         -> %s\n",
           chmod(OWN "/other", 0600) == 0 ? "0" : strerror(errno));
    printf("  chmod 0640 on my own 0644            -> %s\n",
           chmod(OWN "/mine", 0640) == 0 ? "0" : strerror(errno));
    // The set-group-id bit: the caller owns this file, and 3000 is not one of
    // the caller's groups, so the bit goes unless CAP_FSETID. What is read back
    // is the *stored* word, not the call's return.
    if (chmod(OWN "/minegid", 02755) == 0) {
        struct stat st;
        if (stat(OWN "/minegid", &st) == 0) {
            printf("  chmod 2755 on my own, foreign group  -> stored %04o\n",
                   st.st_mode & 07777);
        }
    } else {
        printf("  chmod 2755 on my own, foreign group  -> %s\n", strerror(errno));
    }
    printf("  chown(uid 0) another's 0644          -> %s\n",
           chown(OWN "/other", 0, -1) == 0 ? "0" : strerror(errno));
    // The ids *alone* are not standing: naming what the node already holds is
    // still a chown, so a caller that owns neither the node nor the capability
    // is refused. Both of these are what a "the ids are unchanged, so pass"
    // rule would answer `0` to.
    printf("  chown(1000,-1) another's (a no-op)   -> %s\n",
           chown(OWN "/other", 1000, -1) == 0 ? "0" : strerror(errno));
    printf("  chgrp(1000) another's (a no-op)      -> %s\n",
           chown(OWN "/other", -1, 1000) == 0 ? "0" : strerror(errno));
    printf("  chown(0,-1) my own (a no-op)         -> %s\n",
           chown(OWN "/mine", 0, -1) == 0 ? "0" : strerror(errno));
    printf("  chgrp(3000) my own 0644              -> %s\n",
           chown(OWN "/grp", -1, 3000) == 0 ? "0" : strerror(errno));
    printf("  chgrp(0) my own 0644 (already its)   -> %s\n",
           chown(OWN "/grp", -1, 0) == 0 ? "0" : strerror(errno));
    printf("  chown(-1,-1) another's (nothing named) -> %s\n",
           chown(OWN "/other", -1, -1) == 0 ? "0" : strerror(errno));
    // What a `chown` leaves of the set-id bits, read back from the stored mode.
    // Both fixtures are the caller's own and both calls name nothing at all, so
    // the only difference between them is whether the group the file is in is
    // one of the caller's.
    static const struct {
        const char *path;
        const char *label;
    } bits[] = {
        {OWN "/bitsmine", "its own group"},
        {OWN "/bitsforeign", "a foreign group"},
    };
    for (unsigned i = 0; i < sizeof bits / sizeof *bits; i++) {
        struct stat st;
        int rc = chown(bits[i].path, 0, -1);
        if (rc == 0 && stat(bits[i].path, &st) == 0) {
            printf("  chown(0,-1) my own 6755, %-15s -> stored %04o\n", bits[i].label,
                   st.st_mode & 07777);
        } else {
            printf("  chown(0,-1) my own 6755, %-15s -> %s\n", bits[i].label,
                   rc == 0 ? strerror(errno) : strerror(errno));
        }
    }
    times_matrix();
    printf("  utimensat(NULL) on my own 0644       -> %s\n",
           utimensat(AT_FDCWD, OWN "/mine", NULL, 0) == 0 ? "0" : strerror(errno));
    printf("  utimensat(explicit) on my own 0644   -> %s\n",
           utimensat(AT_FDCWD, OWN "/mine",
                     (struct timespec[]){{1000000000, 0}, {1000000000, 0}}, 0) == 0
               ? "0"
               : strerror(errno));
}

/// The times question's *shape*, per form, on another user's files.
///
/// `utimensat` is not one request: the `ATTR_TOUCH` form (both clocks to *now*,
/// which is what `touch` and `futimens(NULL)` send) accepts write permission,
/// while an explicit pair does not - and the sentinels mix the two, one clock
/// at a time. So the refusal of a form and its errno are what the caller
/// branches on, and both are read off two files: one nobody but its owner may
/// write, and one everybody may.
static void times_matrix(void) {
    static const struct {
        const char *what;
        int uses_times;
        struct timespec ts[2];
    } forms[] = {
        {"NULL (both to now)", 0, {{0, 0}, {0, 0}}},
        {"{NOW, NOW}", 1, {{0, UTIME_NOW}, {0, UTIME_NOW}}},
        {"{NOW, OMIT}", 1, {{0, UTIME_NOW}, {0, UTIME_OMIT}}},
        {"{OMIT, NOW}", 1, {{0, UTIME_OMIT}, {0, UTIME_NOW}}},
        {"{OMIT, explicit}", 1, {{0, UTIME_OMIT}, {1000000000, 0}}},
        {"{explicit, explicit}", 1, {{1000000000, 0}, {1000000000, 0}}},
        {"{OMIT, OMIT}", 1, {{0, UTIME_OMIT}, {0, UTIME_OMIT}}},
    };
    static const char *files[] = {OWN "/other0600", OWN "/other0666"};
    static const char *names[] = {"another's 0600", "another's 0666"};
    printf("  %-22s", "utimensat form");
    for (unsigned f = 0; f < 2; f++) printf(" | %-17s", names[f]);
    printf("\n");
    for (unsigned i = 0; i < sizeof forms / sizeof *forms; i++) {
        printf("  %-22s", forms[i].what);
        for (unsigned f = 0; f < 2; f++) {
            const struct timespec *ts = forms[i].uses_times ? forms[i].ts : NULL;
            int rc = utimensat(AT_FDCWD, files[f], ts, 0);
            printf(" | %-17s", rc == 0 ? "0" : strerror(errno));
        }
        printf("\n");
    }
}

static int own_shape(void) {
    printf("=== uid %d, the owner-shaped rules ===\n", getuid());
    own_row("the whole set", 0);
    own_row("CAP_FSETID dropped", 1u << 4);
    own_row("CAP_FOWNER dropped", 1u << 3);
    own_row("CAP_CHOWN dropped", 1u << 0);
    own_row("the DAC overrides dropped, CAP_FOWNER kept", (1u << 1) | (1u << 2));
    own_row("CAP_FOWNER and CAP_DAC_OVERRIDE dropped", (1u << 3) | (1u << 1));
    own_row("every capability dropped", 0xffffffffu);
    return 0;
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "setns")) return setns_shape();
    if (argc > 1 && !strcmp(argv[1], "dac")) return dac_shape();
    if (argc > 1 && !strcmp(argv[1], "own")) return own_shape();

    printf("=== uid %d, euid %d ===\n", getuid(), geteuid());

    mkdir(FIX, 0777);
    chmod(FIX, 0777);
    mkdir(FIX "/jail", 0777);

    // `capable(CAP_MKNOD)` - `vfs_mknod`: a device node on a filesystem the
    // *parent* namespace owns. The ordinary file beside it is the control.
    unlink(FIX "/reg");
    unlink(FIX "/white");
    report("mknod(reg) in a 0777 directory",
           syscall(SYS_mknod, FIX "/reg", S_IFREG | 0644, 0));
    report("mknod(c 1 3)", syscall(SYS_mknod, FIX "/chr", S_IFCHR | 0644, makedev(1, 3)));
    report("mknod(c 0 0) (the whiteout)", syscall(SYS_mknod, FIX "/white", S_IFCHR | 0644, 0));

    // `capable(CAP_LINUX_IMMUTABLE)` - `fileattr_set`, on a file this process
    // owns, so the answer is the capability and nothing else.
    int fd = open(FIX "/attr", O_CREAT | O_RDWR, 0644);
    if (fd >= 0) {
        unsigned long flags = FS_IMMUTABLE_FL;
        report("ioctl(FS_IOC_SETFLAGS, FS_IMMUTABLE_FL)", ioctl(fd, FS_IOC_SETFLAGS, &flags));
        flags = 0;
        ioctl(fd, FS_IOC_SETFLAGS, &flags);
        close(fd);
    }

    // `capable(CAP_SYS_BOOT)` - `reboot`, with an invalid magic so the
    // capability check is the answer and nothing can reboot.
    report("reboot(0xdeadbeef, 0xdeadbeef, 0, NULL)",
           syscall(SYS_reboot, 0xdeadbeef, 0xdeadbeef, 0, NULL));

    // `capable(CAP_SYSLOG)` - `check_syslog_permissions`. Type 10 is the size
    // of the ring, the cheapest read there.
    char buf[256];
    report("syslog(SYSLOG_ACTION_SIZE_BUFFER, ...)", syscall(SYS_syslog, 10, buf, sizeof buf));

    // `ns_capable(current_user_ns(), CAP_SYS_ADMIN)` - `unshare` of the other
    // namespace kinds. The control for the whole table: this one is *supposed*
    // to pass inside a user namespace.
    report("unshare(CLONE_NEWNS)", syscall(SYS_unshare, CLONE_NEWNS));

    // `ns_capable(sock_net(sk)->user_ns, CAP_NET_RAW)` - `AF_PACKET`. Refused
    // in this sandbox's initial namespace for want of the capability, and the
    // question is what a namespace of its own changes.
    int sock = socket(AF_PACKET, SOCK_RAW, 0);
    report("socket(AF_PACKET, SOCK_RAW)", sock < 0 ? -1 : 0);
    if (sock >= 0) close(sock);

    chroot_in_child();

    // The permission question the same distinction decides, and it is a
    // *different* namespace from the caller's own: a file mode 0600 owned by
    // the unprivileged user outside, read from here. Linux asks
    // `capable_wrt_inode_uidgid(CAP_DAC_READ_SEARCH)`, whose namespace is the
    // *file's* filesystem's - so a caller whose credentials are scoped to a
    // child namespace is refused while the file's own owner passes.
    int ro = open("/tmp/probe_capable_scope_owner0600", O_RDONLY);
    report("open(a 0600 file owned by the outside user)", ro < 0 ? -1 : 0);
    if (ro >= 0) close(ro);

    capabilities();
    return 0;
}
