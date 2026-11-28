/* Probe host Linux's /proc/self/maps shape for t-maps's claims. */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <linux/memfd.h>
#include <fcntl.h>

static void show(const char *tag, void *at) {
    FILE *f = fopen("/proc/self/maps", "r");
    char line[512];
    while (fgets(line, sizeof line, f)) {
        unsigned long s, e;
        if (sscanf(line, "%lx-%lx", &s, &e) != 2) continue;
        if ((unsigned long)at >= s && (unsigned long)at < e) {
            int len = strlen(line);
            int col = -1;
            for (int i = len - 1; i >= 0; i--) {
                if (line[i] == ' ' || line[i] == '\t') { col = i + 1; break; }
            }
            printf("%s: len=%d name_col=%d line=%s", tag, len, col, line);
            fclose(f);
            return;
        }
    }
    printf("%s: NOT FOUND\n", tag);
    fclose(f);
}

int main(void) {
    void *priv = mmap(0, 3*4096, PROT_READ|PROT_WRITE,
                      MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    void *sh = mmap(0, 2*4096, PROT_READ|PROT_WRITE,
                    MAP_SHARED|MAP_ANONYMOUS, -1, 0);
    int mfd = syscall(SYS_memfd_create, "t-maps-buf", 0);
    printf("memfd=%d\n", mfd);
    int tr = ftruncate(mfd, 2*4096);
    printf("ftruncate=%d\n", tr);
    void *mem = mmap(0, 2*4096, PROT_READ|PROT_WRITE, MAP_SHARED, mfd, 0);
    show("private", priv);
    show("shared_anon", sh);
    show("memfd", mem);
    show("image(main)", (void *)(unsigned long)&main);
    show("stack(&argc)", (void *)(unsigned long)&mfd);
    /* heap: grow the break */
    void *cur = sbrk(0);
    void *grown = sbrk(64*1024);
    printf("brk cur=%p grown=%p\n", cur, grown);
    show("heap(old break)", cur);
    /* the exe path */
    char exe[256];
    ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
    exe[n > 0 ? n : 0] = 0;
    printf("exe=%s\n", exe);
    return 0;
}
