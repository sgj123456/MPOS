// What a **write** does to a file's set-id bits, and whether `CAP_FSETID` is
// what spares them.
//
//   cc -O0 -o probe_suid_write probe_suid_write.c && sudo ./probe_suid_write
//
// `chown` and `chmod` are not the only doors that reach those bits: Linux's
// `file_remove_privs` runs them off a `write` and a `truncate` too, which is
// the whole reason the set-uid bit cannot be handed to somebody by editing a
// set-uid program in place. The question this answers is the same one the
// other two doors raised - is it the caller's uid, or a capability?
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>
#include <linux/capability.h>

#define DIR "/tmp/probe_suid_write"

static void set_eff(unsigned long clear) {
    struct __user_cap_header_struct hdr = {_LINUX_CAPABILITY_VERSION_3, 0};
    struct __user_cap_data_struct data[2];
    if (syscall(SYS_capget, &hdr, data) != 0) return;
    data[0].effective = 0xffffffffu & ~clear;
    data[1].effective = 0xffffffffu;
    syscall(SYS_capset, &hdr, data);
}

static void fixture(const char *name, mode_t mode, gid_t gid, uid_t owner) {
    char path[256];
    snprintf(path, sizeof path, DIR "/%s", name);
    close(open(path, O_CREAT | O_RDWR, mode));
    chown(path, owner, gid);
    chmod(path, mode);
}

static unsigned stored(const char *name) {
    char path[256];
    snprintf(path, sizeof path, DIR "/%s", name);
    struct stat st;
    if (stat(path, &st) != 0) return 0;
    return st.st_mode & 07777;
}

/// The bit to lower while the row runs.
static unsigned long current_clear;

/// How the row reaches the file's bytes: a one-byte write, a **zero**-length
/// one (which writes nothing and is the shape that says whether the strip is
/// the write's or the door's), a truncate to zero, and an `ftruncate` that
/// grows a file.
enum how { WRITE1, WRITE0, TRUNC0, GROW, OPEN_TRUNC };

static void row(const char *what, const char *name, mode_t mode, gid_t gid, uid_t owner,
                enum how h) {
    set_eff(0);
    fixture(name, mode, gid, owner);
    unsigned before = stored(name);
    set_eff(current_clear);
    char path[256];
    snprintf(path, sizeof path, DIR "/%s", name);
    int fd = -1;
    if (h == OPEN_TRUNC) {
        fd = open(path, O_WRONLY | O_TRUNC);
        if (fd < 0) {
            printf("  %-46s -> %s\n", what, strerror(errno));
            return;
        }
    } else if (h == TRUNC0) {
        if (truncate(path, 0) != 0) {
            printf("  %-46s -> %s\n", what, strerror(errno));
            return;
        }
    } else {
        fd = open(path, O_WRONLY);
        if (fd < 0) {
            printf("  %-46s -> %s\n", what, strerror(errno));
            return;
        }
        if (h == GROW) {
            if (ftruncate(fd, 8) != 0) {
                printf("  %-46s -> %s\n", what, strerror(errno));
                close(fd);
                return;
            }
        } else if (write(fd, "x", h == WRITE1 ? 1 : 0) != (h == WRITE1 ? 1 : 0)) {
            printf("  %-46s -> %s\n", what, strerror(errno));
            close(fd);
            return;
        }
    }
    if (fd >= 0) close(fd);
    printf("  %-46s -> %04o stored %04o\n", what, before, stored(name));
}

static void table(const char *what, unsigned long clear) {
    printf("--- %s ---\n", what);
    current_clear = clear;
    row("write 1 byte to a 4755 file", "a", 04755, 0, 0, WRITE1);
    row("write 1 byte to a 2755 file (own group)", "b", 02755, 0, 0, WRITE1);
    row("write 1 byte to a 2755 file (foreign grp)", "c", 02755, 3000, 0, WRITE1);
    row("write 1 byte to a 2644 file (sgid, no x)", "d", 02644, 0, 0, WRITE1);
    row("write 0 bytes to a 4755 file", "e", 04755, 0, 0, WRITE0);
    row("write 1 byte to another's writable 4666", "f", 04666, 0, 1000, WRITE1);
    row("truncate a 4755 file to 0", "g", 04755, 0, 0, TRUNC0);
    row("ftruncate a 4755 file up to 8", "h", 04755, 0, 0, GROW);
    row("open a 4755 file with O_TRUNC", "i", 04755, 0, 0, OPEN_TRUNC);
    set_eff(0);
}

int main(void) {
    printf("=== uid 0: what a write takes away ===\n");
    system("rm -rf " DIR " ; mkdir -p " DIR " ; chmod 0777 " DIR);
    table("the whole set", 0);
    table("CAP_FSETID dropped", 1u << CAP_FSETID);
    system("rm -rf " DIR);
    return 0;
}
