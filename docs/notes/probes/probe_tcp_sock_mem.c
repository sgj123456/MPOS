/*
 * What does a TCP socket cost the machine at `socket()` time?
 *
 * The question this probe answers, for the eager-ring divergence this kernel
 * names: Linux allocates the socket object and sets the buffer *limits*, but
 * the receive/send memory is charged as data is queued, so a thousand idle
 * sockets cost little. This kernel builds a 64 KiB receive and a 16 KiB send
 * ring at `socket()`, so the same thousand cost ~80 MiB.
 *
 * It prints the default buffer sizes, the machine's file limits and
 * /proc/net/sockstat's TCP memory line before and after opening 4096 unbound
 * TCP sockets (the descriptor limit raised first - the default 1024 would stop
 * at 1021).
 *
 * Measured on Linux 7.3.6-arch1-2, 2026-12-14:
 *
 *   RECVBUF stored=131072  SENDBUF stored=16384  somaxconn=4096
 *   fs.file-max=9223372036854775807  fs.nr_open=2147483584
 *   mem before: TCP: inuse 14 orphan 0 tw 1 alloc 23 mem 783
 *   opened 4096 idle sockets
 *   mem after:  TCP: inuse 14 orphan 0 tw 1 alloc 4119 mem 783
 *
 * The memory column does not move: Linux charges the rings' memory when data
 * arrives, not when the socket is made. This kernel's rings are eager, so its
 * answer has to be a machine-wide budget (ENOBUFS) rather than Linux's
 * OOM-killer backstop - a named divergence, docs/notes/ §8.0.55.
 *
 * Build: cc -O0 -o probe_tcp_sock_mem probe_tcp_sock_mem.c
 * Run:   ./probe_tcp_sock_mem
 */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <unistd.h>

static int tcp_socket(void)
{
    return socket(AF_INET, SOCK_STREAM, 0);
}

static void sockstat(const char *tag)
{
    FILE *f = fopen("/proc/net/sockstat", "r");
    char line[256] = "";
    if (!f) {
        printf("%s: sockstat unreadable errno=%d\n", tag, errno);
        return;
    }
    while (fgets(line, sizeof line, f)) {
        if (strncmp(line, "TCP:", 4) == 0)
            break;
    }
    fclose(f);
    printf("%-12s %s", tag, line);
}

static long file_limit(const char *path)
{
    FILE *f = fopen(path, "r");
    long v = -1;
    if (f) {
        if (fscanf(f, "%ld", &v) != 1)
            v = -1;
        fclose(f);
    }
    return v;
}

static int default_buffer(int fd, int opt)
{
    int v = 0;
    socklen_t len = sizeof v;
    if (getsockopt(fd, SOL_SOCKET, opt, &v, &len) != 0)
        return -1;
    return v;
}

int main(void)
{
    struct rlimit lim = { 65536, 65536 };
    if (setrlimit(RLIMIT_NOFILE, &lim) != 0)
        printf("setrlimit failed errno=%d\n", errno);

    int one = tcp_socket();
    printf("RECVBUF stored=%d  SENDBUF stored=%d  somaxconn=%ld\n",
           default_buffer(one, SO_RCVBUF), default_buffer(one, SO_SNDBUF),
           file_limit("/proc/sys/net/core/somaxconn"));
    close(one);
    printf("fs.file-max=%ld  fs.nr_open=%ld\n",
           file_limit("/proc/sys/fs/file-max"), file_limit("/proc/sys/fs/nr_open"));

    sockstat("mem before:");

    /* Hold every socket: a closed socket would not be counted. */
    int n = 4096;
    int *fds = calloc((size_t)n, sizeof *fds);
    int made = 0;
    for (; made < n; made++) {
        fds[made] = tcp_socket();
        if (fds[made] < 0)
            break;
    }
    printf("opened %d idle sockets%s\n", made, made < n ? " (stopped early)" : "");
    if (made < n)
        printf("stopped at %d errno=%d\n", made, errno);

    sockstat("mem after: ");

    for (int i = 0; i < made; i++)
        close(fds[i]);
    free(fds);
    return 0;
}
