// What `F_GETLK`'s `l_pid` is, when the holder and the reader are not in the same
// pid namespace.
//
// Linux fills it with `pid_nr_ns(holder, reader's namespace)` - the holder's
// number *where the reader stands*, and 0 when the holder has none there - which
// is the same rule every pid-crossing call follows. A kernel that stored the
// holder's number as it looked in the holder's own namespace would answer
// something a reader inside a namespace cannot act on, and one that stored the
// machine's slot would answer a number that means nothing there.
//
// Run as `unshare -Ur <probe>`.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

/// `F_GETLK` for a write lock over the whole file; answers `l_pid`.
static int ask_lpid(int fd) {
    struct flock probe;
    memset(&probe, 0, sizeof probe);
    probe.l_type = F_WRLCK;
    probe.l_whence = SEEK_SET;
    probe.l_start = 0;
    probe.l_len = 0;
    if (fcntl(fd, F_GETLK, &probe) != 0) {
        return -1000 - errno;
    }
    return probe.l_pid;
}

int main(void) {
    char path[] = "/tmp/probe-getlk-XXXXXX";
    int fd = mkstemp(path);
    if (fd < 0) {
        perror("mkstemp");
        return 2;
    }
    if (ftruncate(fd, 4096) != 0) {
        perror("ftruncate");
        return 2;
    }
    printf("nothing is locking it yet: l_pid = %d\n", ask_lpid(fd));

    // A lock the *outer* process holds, which a reader inside the namespace has
    // no number for at all - Linux's `pid_nr_ns` answers 0 there.
    char path2[] = "/tmp/probe-getlk-XXXXXX";
    int outer_fd = mkstemp(path2);
    struct flock w;
    memset(&w, 0, sizeof w);
    w.l_type = F_WRLCK;
    w.l_whence = SEEK_SET;
    if (outer_fd < 0 || ftruncate(outer_fd, 4096) != 0 || fcntl(outer_fd, F_SETLK, &w) != 0) {
        perror("outer lock");
        return 2;
    }

    if (unshare(CLONE_NEWPID) != 0) {
        perror("unshare(CLONE_NEWPID)");
        return 2;
    }
    pid_t a = fork();
    if (a == 0) {
        // A: pid 1 of the new namespace, and the holder.
        struct flock w;
        memset(&w, 0, sizeof w);
        w.l_type = F_WRLCK;
        w.l_whence = SEEK_SET;
        if (fcntl(fd, F_SETLK, &w) != 0) {
            dprintf(2, "A: F_SETLK failed: %s\n", strerror(errno));
            _exit(2);
        }
        dprintf(2, "A: holds a write lock, my pid here is %d\n", (int)getpid());
        pid_t b = fork();
        if (b == 0) {
            // B: the second task *inside* the namespace, reading the lock A
            // holds. A is 1 where B stands.
            int lpid = ask_lpid(fd);
            dprintf(2, "B: l_pid = %d (A is %d where B stands)\n", lpid, 1);
            int outer = ask_lpid(outer_fd);
            dprintf(2, "B: a lock held *outside* the namespace answers l_pid = %d\n", outer);
            _exit(0);
        }
        waitpid(b, NULL, 0);
        for (;;) {
            sleep(1);
        }
    }
    sleep(1);
    // The reader outside the namespace: A's number *here* is what `fork`
    // answered, and that is what `l_pid` should carry.
    printf("outside: l_pid = %d (A's number here is %d)\n", ask_lpid(fd), (int)a);
    kill(a, SIGKILL);
    waitpid(a, NULL, 0);
    unlink(path);
    return 0;
}
