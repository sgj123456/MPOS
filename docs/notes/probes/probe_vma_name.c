#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <unistd.h>

#ifndef PR_SET_VMA
#define PR_SET_VMA 0x53564d41
#endif
#define PR_SET_VMA_ANON_NAME 0

static void show(const char *what, long rc) {
    int e = errno;
    printf("%-52s rc=%-4ld errno=%d (%s)\n", what, rc, e, strerror(e));
}
static void maps_around(void *addr) {
    FILE *f = fopen("/proc/self/maps", "r");
    char line[512];
    unsigned long a = (unsigned long)addr;
    while (f && fgets(line, sizeof line, f)) {
        unsigned long s, e;
        if (sscanf(line, "%lx-%lx", &s, &e) == 2 && a >= s && a < e) {
            printf("  maps: %s", line);
            break;
        }
    }
    if (f) fclose(f);
}

int main(void) {
    size_t pg = 4096;
    char *p = mmap(NULL, 4 * pg, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    printf("mapping at %p\n", p);
    maps_around(p);

    errno = 0; show("name the whole mapping", prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME, p, 4 * pg, "mpos-anon"));
    maps_around(p);

    errno = 0; show("name only the second page", prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME, p + pg, pg, "second"));
    maps_around(p);
    maps_around(p + pg);

    errno = 0; show("a name past 80 bytes", prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME, p, pg,
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"));
    errno = 0; show("an 80-byte name exactly", prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME, p, pg,
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567"));
    errno = 0; show("a misaligned start", prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME, p + 1, pg, "x"));
    errno = 0; show("len 0", prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME, p, 0, "x"));
    errno = 0; show("an unmapped range", prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME, (void *)0x1000000000UL, pg, "x"));
    errno = 0; show("a bad name pointer", prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME, p, pg, (char *)0x10));
    errno = 0; show("an empty name", prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME, p, pg, ""));
    maps_around(p);
    errno = 0; show("a null name clears it", prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME, p, 4 * pg, NULL));
    maps_around(p);
    errno = 0; show("an unknown PR_SET_VMA sub-op", prctl(PR_SET_VMA, 99, p, pg, "x"));

    /* a file mapping: is it refused? */
    int fd = open("/etc/hostname", O_RDONLY);
    if (fd >= 0) {
        char *f = mmap(NULL, pg, PROT_READ, MAP_PRIVATE, fd, 0);
        errno = 0; show("naming a file mapping", prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME, f, pg, "file"));
        maps_around(f);
        close(fd);
    }
    return 0;
}
