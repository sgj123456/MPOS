/*
 * probe_desc_mode.c - what `fstat` says a descriptor that is not a file *is*.
 *
 * Build: cc -O2 -o probe-desc-mode probe_desc_mode.c
 * Run:   ./probe-desc-mode
 *
 * The question is the one a build tool asks of its own descriptors: cargo's
 * jobserver client fstats the fds named by `CARGO_MAKEFLAGS` and refuses them
 * unless `S_ISFIFO` holds - `file descriptor 3 ... is not a pipe`. Measured on
 * the host 2026-12-16, and mirrored by `t-fstat`'s claims in the guest
 * (`docs/notes/` §12.10), which answered `S_IFREG|0644` for both of the first
 * two rows before the fix.
 *
 *   anonymous pipe   S_IFIFO|0600      - `pipefs`'s inode
 *   socketpair end   S_IFSOCK|0777     - what `unix_bind` puts on a socket
 *   bound socket fd  S_IFSOCK|0777     - the descriptor, never the umask
 *   bound socket name S_IFSOCK|0755    - 0777 & ~umask, the *name*'s answer
 *   /dev/null        S_IFCHR|0666
 *   regular file     S_IFREG|0644
 *
 * The last two are why the bug is narrow: the type tag was already right for
 * a node with a name, and wrong only for the anonymous families, whose inode
 * had no kind of its own and said `File`.
 */
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <fcntl.h>
#include <unistd.h>

#define NAME "/tmp/probe-desc-mode.sock"

int main(void) {
    struct stat st;

    int p[2];
    if (pipe(p) == 0) {
        fstat(p[0], &st);
        printf("anonymous pipe    : %#o\n", st.st_mode);
    }

    int s[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, s) == 0) {
        fstat(s[0], &st);
        printf("socketpair end    : %#o\n", st.st_mode);
    }

    int b = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un a;
    memset(&a, 0, sizeof a);
    a.sun_family = AF_UNIX;
    strcpy(a.sun_path, NAME);
    unlink(NAME);
    if (b >= 0 && bind(b, (struct sockaddr *)&a, sizeof a) == 0) {
        fstat(b, &st);
        printf("bound socket fd   : %#o\n", st.st_mode);
        stat(NAME, &st);
        printf("bound socket name : %#o\n", st.st_mode);
        unlink(NAME);
    }

    int n = open("/dev/null", O_RDONLY);
    if (n >= 0) {
        fstat(n, &st);
        printf("/dev/null         : %#o\n", st.st_mode);
    }

    const char *path = "/etc/hostname";
    int r = open(path, O_RDONLY);
    if (r >= 0) {
        fstat(r, &st);
        printf("regular file      : %#o\n", st.st_mode);
    }
    return 0;
}