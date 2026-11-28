// What does `/proc/<pid>/fd/<N>` report about *itself*, and about the
// directory it lives in?
//
// This is the instrument behind docs/notes/ §15.54 and `docs/uapi/` §5.2 (d):
// `lstat` of a descriptor's second name is the door that stops at the link, and
// the kernel has to know four things the kind's defaults get wrong.
//
//   cc -O0 -o probe_proclink_mode probe_proclink_mode.c
//   ./probe_proclink_mode
//
// `lstat` through `syscall(2)` rather than through a libc wrapper, so nothing
// between here and the kernel can rewrite the word being measured.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static int lstat_raw(const char *path, struct stat *st) {
    return (int)syscall(SYS_lstat, path, st);
}

static void show(const char *what, const char *path) {
    struct stat st;
    if (lstat_raw(path, &st) < 0) {
        printf("%-46s %s (errno %d)\n", what, strerror(errno), errno);
        return;
    }
    printf("%-46s mode=%04o size=%lld\n", what, (unsigned)(st.st_mode & 07777),
           (long long)st.st_size);
}

int main(void) {
    // One descriptor per direction, plus the flag with neither.
    static const struct {
        const char *what;
        int flags;
    } ways[] = {
        {"O_RDONLY", O_RDONLY},
        {"O_WRONLY", O_WRONLY},
        {"O_RDWR", O_RDWR},
        {"O_PATH", O_PATH},
    };
    for (unsigned i = 0; i < sizeof ways / sizeof *ways; i++) {
        int fd = open("/dev/null", ways[i].flags);
        if (fd < 0) {
            printf("%-46s open failed (errno %d)\n", ways[i].what, errno);
            continue;
        }
        char link[64];
        snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
        char what[80];
        snprintf(what, sizeof what, "%s descriptor's link", ways[i].what);
        show(what, link);
        close(fd);
    }

    // A directory's descriptor is read-only even when it is opened for reading,
    // and a socketpair's ends carry one bit each.
    {
        int dfd = open("/tmp", O_RDONLY | O_DIRECTORY);
        if (dfd >= 0) {
            char link[64];
            snprintf(link, sizeof link, "/proc/self/fd/%d", dfd);
            show("a directory's O_RDONLY link", link);
            close(dfd);
        }
    }

    // The size is the link's own, not the text `readlink` answers.
    {
        int fd = open("/dev/null", O_RDONLY);
        char link[64];
        snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
        char target[256];
        ssize_t n = readlink(link, target, sizeof target);
        show("a /dev/null descriptor's link (size 64?)", link);
        printf("%-46s readlink=%zd text=\"%.*s\"\n", "and what readlink says of it", n,
               (int)(n < 0 ? 0 : n), target);
        close(fd);
    }

    // Every magic link that names something other than a descriptor.
    static const char *others[] = {"/proc/self/exe", "/proc/self/cwd", "/proc/self/root",
                                   "/proc/self/ns/mnt", "/proc/self"};
    for (unsigned i = 0; i < sizeof others / sizeof *others; i++) {
        char what[80];
        snprintf(what, sizeof what, "%s (not a descriptor)", others[i]);
        show(what, others[i]);
    }

    // The directory the links live in: its mode, and whether its size is the
    // number of descriptors it lists (a hole is a number, not a span).
    show("/proc/self/fd itself", "/proc/self/fd");
    int hole = open("/dev/null", O_RDONLY);
    int high = dup2(hole, 200);
    int third = open("/dev/null", O_RDONLY);
    show("with three open, one at 200", "/proc/self/fd");
    printf("    (descriptors: %d, %d, %d - the size above is a count, not fd 201)\n", hole,
           high, third);
    close(hole);
    close(high);
    close(third);
    show("after closing them again", "/proc/self/fd");
    return 0;
}
