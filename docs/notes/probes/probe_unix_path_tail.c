/* What Linux does with a sockaddr_un path's bytes after its terminator, and
 * with a path that fills the 108-byte field.  Linux's unix_validate_addr says
 * "ignore trailing garbage"; this measures that claim through bind, connect,
 * getsockname and sendto, one fresh name per scenario. */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

static const char *dir = "/tmp/mpos-probe-unix-tail";

static void clear(void) {
    char cmd[256];
    snprintf(cmd, sizeof cmd, "rm -rf %s", dir);
    if (system(cmd) != 0) { }
    if (mkdir(dir, 0700) != 0) perror("mkdir");
}

static int bind_name(const void *name, socklen_t len, int typ) {
    int fd = socket(AF_UNIX, typ, 0);
    if (fd < 0) { perror("socket"); return -1; }
    int r = bind(fd, (const struct sockaddr *)name, len);
    printf("  bind ret=%d errno=%d (%s)\n", r, r < 0 ? errno : 0,
           r < 0 ? strerror(errno) : "ok");
    return fd;
}

static void called_getsockname(int fd, const char *what) {
    struct sockaddr_un out;
    socklen_t len = sizeof out;
    memset(&out, 0xAA, sizeof out);
    int r = getsockname(fd, (struct sockaddr *)&out, &len);
    printf("  %s getsockname ret=%d errno=%d len=%u path0=%d path_bytes=",
           what, r, r < 0 ? errno : 0, (unsigned)len, out.sun_path[0]);
    if (r == 0) {
        unsigned start = (unsigned)offsetof(struct sockaddr_un, sun_path);
        for (unsigned i = start; i < (unsigned)len && i < start + 16; i++)
            printf("%02x", (unsigned char)((const unsigned char *)&out)[i]);
    }
    printf("\n");
}

int main(void) {
    clear();

    puts("A: path \"abc\" + NUL + non-zero garbage \"XYZ\", addrlen covers it");
    {
        struct sockaddr_un a;
        memset(&a, 0, sizeof a);
        a.sun_family = AF_UNIX;
        memcpy(a.sun_path, "abc\0XYZ", 7);
        int fd = bind_name(&a, offsetof(struct sockaddr_un, sun_path) + 7, SOCK_STREAM);
        if (fd >= 0) called_getsockname(fd, "A");
        if (fd >= 0) close(fd);
        printf("  node abc exists=%d\n", access("/tmp/mpos-probe-unix-tail/abc", F_OK) == 0);
    }

    puts("B: path \"abc2\" + NUL + all-zero tail (addrlen 12)");
    {
        struct sockaddr_un a;
        memset(&a, 0, sizeof a);
        a.sun_family = AF_UNIX;
        memcpy(a.sun_path, "abc2", 4);
        int fd = bind_name(&a, offsetof(struct sockaddr_un, sun_path) + 12, SOCK_STREAM);
        if (fd >= 0) called_getsockname(fd, "B");
        if (fd >= 0) close(fd);
    }

    puts("C: path \"abc3\" with no NUL, addrlen exactly 3 bytes of name");
    {
        struct sockaddr_un a;
        memset(&a, 0, sizeof a);
        a.sun_family = AF_UNIX;
        memcpy(a.sun_path, "abc3", 4);
        int fd = bind_name(&a, offsetof(struct sockaddr_un, sun_path) + 4, SOCK_STREAM);
        if (fd >= 0) called_getsockname(fd, "C");
        if (fd >= 0) close(fd);
    }

    puts("D: 107-byte name, no NUL, addrlen 2+107");
    {
        struct sockaddr_un a;
        memset(&a, 0, sizeof a);
        a.sun_family = AF_UNIX;
        memset(a.sun_path, 'd', 107);
        int fd = bind_name(&a, offsetof(struct sockaddr_un, sun_path) + 107, SOCK_STREAM);
        if (fd >= 0) called_getsockname(fd, "D");
        if (fd >= 0) close(fd);
    }

    puts("E: 108-byte field all non-NUL, addrlen 2+108");
    {
        struct sockaddr_un a;
        memset(&a, 0, sizeof a);
        a.sun_family = AF_UNIX;
        memset(a.sun_path, 'e', 108);
        int fd = bind_name(&a, offsetof(struct sockaddr_un, sun_path) + 108, SOCK_STREAM);
        if (fd >= 0) called_getsockname(fd, "E");
        if (fd >= 0) close(fd);
    }

    puts("F: addrlen 2+109 (past the struct)");
    {
        struct sockaddr_un a;
        memset(&a, 0, sizeof a);
        a.sun_family = AF_UNIX;
        memcpy(a.sun_path, "abc5", 4);
        int fd = bind_name(&a, offsetof(struct sockaddr_un, sun_path) + 109, SOCK_STREAM);
        if (fd >= 0) close(fd);
    }

    puts("G: connect to \"abc\" after A bound \"abc\\0XYZ\"");
    {
        struct sockaddr_un a;
        memset(&a, 0, sizeof a);
        a.sun_family = AF_UNIX;
        memcpy(a.sun_path, "abc", 3);
        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
        int r = connect(fd, (struct sockaddr *)&a, offsetof(struct sockaddr_un, sun_path) + 3);
        printf("  connect ret=%d errno=%d (%s)\n", r, r < 0 ? errno : 0,
               r < 0 ? strerror(errno) : "ok");
        close(fd);
    }

    puts("H: unconnected SOCK_DGRAM sendto \"abc\\0tail\" after A's stream socket (type mismatch)");
    {
        struct sockaddr_un a;
        memset(&a, 0, sizeof a);
        a.sun_family = AF_UNIX;
        memcpy(a.sun_path, "abc\0tail", 8);
        int fd = socket(AF_UNIX, SOCK_DGRAM, 0);
        int r = sendto(fd, "x", 1, 0, (struct sockaddr *)&a,
                       offsetof(struct sockaddr_un, sun_path) + 8);
        printf("  sendto ret=%d errno=%d (%s)\n", r, r < 0 ? errno : 0,
               r < 0 ? strerror(errno) : "ok");
        close(fd);
    }

    puts("I: abstract \"\\0abc\\0XYZ\" - trailing bytes are the name");
    {
        struct sockaddr_un a;
        memset(&a, 0, sizeof a);
        a.sun_family = AF_UNIX;
        a.sun_path[0] = 0;
        memcpy(a.sun_path + 1, "abc\0XYZ", 7);
        int fd = bind_name(&a, offsetof(struct sockaddr_un, sun_path) + 8, SOCK_DGRAM);
        if (fd >= 0) called_getsockname(fd, "I");
        if (fd >= 0) close(fd);
    }

    clear();
    return 0;
}
