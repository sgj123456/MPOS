/* probe_inotify_rename.c - what Linux reports when a rename replaces a name.
 *
 * Measured 2026-11-13, Linux 7.2.14, as a plain user in a scratch directory:
 *   gcc -O1 -o /tmp/p probe_inotify_rename.c && /tmp/p
 *
 * The shape, and what a name's own watch hears:
 *
 *  - the watched directory hears ONLY the moved pair - IN_MOVED_FROM for the
 *    source and IN_MOVED_TO for the victim, on one cookie, and no IN_DELETE
 *    for the name that went: a replace is one move, not a delete plus a
 *    create (inotify's own suppression of the internal unlink in vfs_rename);
 *  - the VICTIM's own watch hears IN_DELETE_SELF then IN_IGNORED - it is
 *    retired - and a later inotify_rm_watch of that wd is EINVAL;
 *  - a write to the new name (the source's inode) reaches no queue: the
 *    victim's watch died with its inode.
 *
 * mpos's rename copies the body into a fresh inode and unlinks the victim on
 * the way, so the second line is the one its kernel had to learn to say.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/inotify.h>
#include <unistd.h>

#define DIR "/tmp/inotify-rename-probe"

static void drain(int fd, const char *tag) {
    char buf[4096];
    ssize_t n;
    printf("%s:\n", tag);
    while ((n = read(fd, buf, sizeof buf)) > 0) {
        for (char *p = buf; p < buf + n;) {
            struct inotify_event *e = (void *)p;
            printf("  wd=%d mask=0x%08x cookie=%u%s%s\n", e->wd, e->mask, e->cookie,
                   e->len ? " name=" : "", e->len ? e->name : "");
            p += sizeof *e + e->len;
        }
    }
    fflush(stdout);
}

int main(void) {
    system("rm -rf " DIR " && mkdir -p " DIR);
    int fd = inotify_init1(IN_NONBLOCK);
    int wd_dir = inotify_add_watch(fd, DIR,
                                   IN_CREATE | IN_DELETE | IN_MOVED_FROM | IN_MOVED_TO |
                                       IN_MOVE_SELF | IN_DELETE_SELF);
    int a = open(DIR "/victim", O_CREAT | O_WRONLY, 0644);
    int b = open(DIR "/source", O_CREAT | O_WRONLY, 0644);
    write(a, "x", 1);
    write(b, "y", 1);
    close(a);
    close(b);
    int wd_victim = inotify_add_watch(fd, DIR "/victim",
                                      IN_DELETE_SELF | IN_MOVE_SELF | IN_MODIFY);
    printf("wd dir=%d victim=%d\n", wd_dir, wd_victim);
    drain(fd, "before rename");
    printf("rename source->victim = %d\n", rename(DIR "/source", DIR "/victim"));
    drain(fd, "after the replacing rename");
    errno = 0; /* the non-blocking drain above leaves EAGAIN behind */
    int retired = inotify_rm_watch(fd, wd_victim);
    printf("rm_watch(victim) = %d errno=%d\n", retired, errno);
    int c = open(DIR "/victim", O_WRONLY | O_APPEND);
    write(c, "z", 1);
    close(c);
    drain(fd, "write to the new name");
    return 0;
}
