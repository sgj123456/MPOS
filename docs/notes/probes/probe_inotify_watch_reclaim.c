// probe_inotify_watch_reclaim.c - what closing an inotify instance does to its
// share of `fs.inotify.max_user_watches` on real Linux.
//
// The question §8.0.38 asks is a lifetime one: a watch row is charged to the
// *user's* watch count while its descriptor exists, and Linux's `inotify_release`
// runs `fsnotify_destroy_group`, which frees every mark and returns their
// charges. This probe measures that from the outside with the smallest possible
// ceiling:
//
//   * the runner lowers `max_user_watches` to 2 (as root - the file is `0644`,
//     and the count is per *user*);
//   * the probe adds two watches on two directories it keeps alive, then a third
//     on a different one, which must answer ENOSPC;
//   * it closes the instance, opens a fresh one, and adds one watch on the third
//     directory. On Linux that is served: the closed instance's two charges are
//     back. A kernel that keeps the rows - this kernel before the sweep - answers
//     ENOSPC here.
//
// Run as root with the probe itself under a **fresh real uid**, because Linux's
// watch count lives on `struct user_struct` keyed by the real uid - a fresh user
// namespace does not reset it, and root's own count on this host already carried
// what its services held, which made the first add answer ENOSPC for the wrong
// reason. The measured shape used uid 54321 in a group that can traverse the
// fixture:
//
//   max_user_watches=2
//   first add sub0=1 sub1=2 probe=-28
//   after close probe=1
//   watch-charge-reclaimed=true
//
// The runner that owns the sysctl and restores it is
// `build/probe-inotify/run.sh`, and the fixture directory must be empty and
// writable by the probe's uid. Compiled against the host headers, not the
// guest's.
#define _GNU_SOURCE

#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/stat.h>
#include <unistd.h>

// The directory probe, answering the wd or the negated errno.
static int add(int fd, const char *path) {
    int wd = inotify_add_watch(fd, path, IN_CREATE);
    if (wd >= 0)
        return wd;
    return -errno;
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s <empty-fixture-dir>\n", argv[0]);
        return 2;
    }
    char sub0[4096], sub1[4096], probe[4096];
    if (snprintf(sub0, sizeof sub0, "%s/sub0", argv[1]) >= (int)sizeof sub0 ||
        snprintf(sub1, sizeof sub1, "%s/sub1", argv[1]) >= (int)sizeof sub1 ||
        snprintf(probe, sizeof probe, "%s/probe", argv[1]) >= (int)sizeof probe) {
        fprintf(stderr, "fixture path too long\n");
        return 2;
    }
    if (mkdir(sub0, 0700) != 0) {
        perror(sub0);
        return 2;
    }
    if (mkdir(sub1, 0700) != 0) {
        perror(sub1);
        return 2;
    }
    if (mkdir(probe, 0700) != 0) {
        perror(probe);
        return 2;
    }

    int first = inotify_init1(IN_NONBLOCK);
    if (first < 0) {
        perror("inotify_init1");
        return 2;
    }
    int a = add(first, sub0);
    int b = add(first, sub1);
    int c = add(first, probe);
    printf("first add sub0=%d sub1=%d probe=%d\n", a, b, c);
    if (close(first) != 0) {
        perror("close");
        return 2;
    }

    int second = inotify_init1(IN_NONBLOCK);
    if (second < 0) {
        perror("inotify_init1 second");
        return 2;
    }
    int d = add(second, probe);
    printf("after close probe=%d\n", d);
    close(second);

    // The claim is the second add: the closed instance's two charges are gone.
    int ok = a >= 0 && b >= 0 && c == -ENOSPC && d >= 0;
    printf("watch-charge-reclaimed=%s\n", ok ? "true" : "false");
    return ok ? 0 : 1;
}