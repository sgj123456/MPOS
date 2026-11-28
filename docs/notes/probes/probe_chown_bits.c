// Which of a node's set-id bits a `chown` takes away, and which a `chmod` may
// keep - and whether a capability or a group membership can save either.
//
//   cc -O0 -o probe_chown_bits probe_chown_bits.c && sudo ./probe_chown_bits
//
// The question is finer than "an unprivileged chown drops the set-id bits",
// which is the rule this kernel wrote down. The rows below are built to tell
// apart:
//
//   * is it the *caller's uid* that spares them (the old rule), or nothing?
//   * is it naming an id, or actually changing one?
//   * is the set-group-id bit spared by being in the group / CAP_FSETID?
//   * is a group without group-execute spared (it is a locking mark, not an
//     authority, and Linux says so)?
//   * does a `chmod` take the set-**uid** bit too, or only the group's?
//   * is a directory spared?
//
// Every row remakes its fixture **while the whole set is held** - the call that
// makes one is itself a `chmod`/`chown`, so a fixture made with a capability
// already lowered would carry the previous row's answer rather than the mode
// this row names.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/capability.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>
#include <linux/capability.h>

#define DIR "/tmp/probe_chown_bits"

/// The caller's own group, and one it is not in: the two arms of "am I in the
/// group this file runs as".
#define MYGRP 0
#define OTHERGRP 3000

static void set_eff(unsigned long clear) {
    struct __user_cap_header_struct hdr = {_LINUX_CAPABILITY_VERSION_3, 0};
    struct __user_cap_data_struct data[2];
    if (syscall(SYS_capget, &hdr, data) != 0) return;
    data[0].effective = 0xffffffffu & ~clear;
    data[1].effective = 0xffffffffu;
    syscall(SYS_capset, &hdr, data);
}

/// A fresh fixture: `mode`, owned by uid 0 with group `gid`. `kind` is 'f' for
/// a regular file and 'd' for a directory. Called with the whole set held.
static void fixture(const char *name, mode_t mode, gid_t gid, char kind) {
    char path[256];
    snprintf(path, sizeof path, DIR "/%s", name);
    if (kind == 'd') {
        mkdir(path, 0777);
    } else {
        close(open(path, O_CREAT | O_RDWR, mode));
    }
    chown(path, 0, gid);
    chmod(path, mode);
}

static unsigned stored(const char *name) {
    char path[256];
    snprintf(path, sizeof path, DIR "/%s", name);
    struct stat st;
    if (stat(path, &st) != 0) return 0;
    return st.st_mode & 07777;
}

/// The capability the table being run has lowered, which the two row helpers
/// read: a fixture is always made with the whole set and only then is the bit
/// dropped.
static unsigned long current_clear;

/// One `chown` row.
static void chown_row(const char *what, const char *name, mode_t mode, gid_t gid,
                      uid_t uid, gid_t newgid, char kind) {
    set_eff(0);
    fixture(name, mode, gid, kind);
    unsigned before = stored(name);
    set_eff(current_clear);
    char path[256];
    snprintf(path, sizeof path, DIR "/%s", name);
    if (chown(path, uid, newgid) != 0) {
        printf("  %-48s -> %s\n", what, strerror(errno));
        return;
    }
    printf("  %-48s -> %04o stored %04o\n", what, before, stored(name));
}

/// One `chmod` row.
static void chmod_row(const char *what, const char *name, mode_t mode, gid_t gid,
                      mode_t want, char kind) {
    set_eff(0);
    fixture(name, mode, gid, kind);
    unsigned before = stored(name);
    set_eff(current_clear);
    char path[256];
    snprintf(path, sizeof path, DIR "/%s", name);
    if (chmod(path, want) != 0) {
        printf("  %-48s -> %s\n", what, strerror(errno));
        return;
    }
    printf("  %-48s -> %04o stored %04o\n", what, before, stored(name));
}

static void chown_table(void) {
    chown_row("chown(0,-1) 6755 own group (nothing changes)", "a", 06755, MYGRP, 0, -1, 'f');
    chown_row("chown(-1,0) 6755 own group (nothing changes)", "b", 06755, MYGRP, -1, MYGRP, 'f');
    chown_row("chown(0,0) 6755 own group (nothing changes)", "c", 06755, MYGRP, 0, MYGRP, 'f');
    chown_row("chown(-1,-1) 6755 (nothing named at all)", "d", 06755, MYGRP, -1, -1, 'f');
    chown_row("chown(0,-1) 6755 foreign group", "e", 06755, OTHERGRP, 0, -1, 'f');
    chown_row("chown(-1,3000) 6755 (moves to a foreign group)", "f", 06755, MYGRP, -1, OTHERGRP, 'f');
    // A group with no execute bit: the sgid there is a locking mark, not an
    // authority, and Linux names that exception.
    chown_row("chown(0,-1) 6644 own group (sgid, no group-x)", "g", 06644, MYGRP, 0, -1, 'f');
    // ... and the same question asked of the set-uid bit on its own.
    chown_row("chown(0,-1) 4644 own group (suid, no exec)", "h", 04644, MYGRP, 0, -1, 'f');
    // A directory: the bits mean something else there entirely.
    chown_row("chown(0,-1) 6755 directory", "i", 06755, MYGRP, 0, -1, 'd');
}

static void chmod_table(void) {
    chmod_row("chmod 6755 on own group", "j", 0644, MYGRP, 06755, 'f');
    chmod_row("chmod 6755 on a foreign group", "k", 0644, OTHERGRP, 06755, 'f');
    chmod_row("chmod 2644 on a foreign group (no group-x)", "l", 0644, OTHERGRP, 02644, 'f');
    chmod_row("chmod 4644 on a foreign group (suid only)", "m", 0644, OTHERGRP, 04644, 'f');
    chmod_row("chmod 6755 on a directory, foreign group", "n", 0755, OTHERGRP, 06755, 'd');
}

static void table(const char *what, unsigned long clear) {
    printf("--- %s ---\n", what);
    current_clear = clear;
    chown_table();
    chmod_table();
    set_eff(0);
}

int main(void) {
    printf("=== uid 0: what a chown takes away, and what a chmod may keep ===\n");
    system("rm -rf " DIR " ; mkdir -p " DIR " ; chmod 0777 " DIR);
    table("the whole set", 0);
    table("CAP_FSETID dropped", 1u << CAP_FSETID);
    table("CAP_FOWNER dropped", 1u << CAP_FOWNER);
    table("CAP_CHOWN dropped", 1u << CAP_CHOWN);
    system("rm -rf " DIR);
    return 0;
}
