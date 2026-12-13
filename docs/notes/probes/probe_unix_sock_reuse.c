// probe_unix_sock_reuse.c - does a socket's inode number come back after the
// socket closes?
//
// A registry that keeps a monotonic slot number and never reuses it grows a
// row per socket for the life of the boot. The reading a program can take is
// the socket's inode number: fstat on an AF_UNIX socket answers one, and if
// the kernel recycles it a create/close/create round reads the same number.
//
// Build: cc -O2 -o probe_unix_sock_reuse probe_unix_sock_reuse.c
// Run:   ./probe_unix_sock_reuse

#define _GNU_SOURCE
#include <stdio.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

static ino_t ino_of(int fd) {
    struct stat st;
    if (fstat(fd, &st) != 0)
        return 0;
    return st.st_ino;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    int first = socket(AF_UNIX, SOCK_STREAM, 0);
    ino_t a = ino_of(first);
    close(first);
    int second = socket(AF_UNIX, SOCK_STREAM, 0);
    ino_t b = ino_of(second);
    close(second);
    int third = socket(AF_UNIX, SOCK_STREAM, 0);
    ino_t c = ino_of(third);
    close(third);
    printf("inos %llu %llu %llu reused=%d\n",
           (unsigned long long)a, (unsigned long long)b, (unsigned long long)c,
           a == b && b == c);

    // And the same shape with a live socket between: two sockets open, the
    // first closed, a third made - does it take the hole?
    int x = socket(AF_UNIX, SOCK_STREAM, 0);
    int y = socket(AF_UNIX, SOCK_STREAM, 0);
    ino_t xi = ino_of(x), yi = ino_of(y);
    close(x);
    int z = socket(AF_UNIX, SOCK_STREAM, 0);
    ino_t zi = ino_of(z);
    close(y);
    close(z);
    printf("hole %llu %llu -> %llu took_hole=%d\n",
           (unsigned long long)xi, (unsigned long long)yi,
           (unsigned long long)zi, zi == xi);
    return 0;
}
