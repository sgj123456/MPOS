/*
 * probe-mincore.c - does `mincore` on a *file* mapping answer page-cache or
 * page-table residency?
 *
 * Build:  cc -O0 -o probe-mincore probe-mincore.c
 * Run:    ./probe-mincore            (writes f.bin beside itself)
 *
 * Measured on Linux 7.3.6 (x86_64, ext4 root, st_dev 259:0):
 *
 *   fresh mapping, cached file:  mincore ret=0 vec=1
 *   posix_fadvise DONTNEED       ret=0
 *   after DONTNEED, fresh map:   mincore ret=0 vec=0
 *   after touching:              mincore ret=0 vec=1
 *
 * The answer is the **page cache**, not this mapping's page table: nothing
 * was faulted in the first case and `vec` still read 1. This is the fact a
 * fixture needs to prove "the page is cold before I fault it", and the fact
 * this kernel cannot answer without a page cache (docs/BUGS.md BUG-111):
 * its `mincore` reads the mapping's PTE, so a never-touched file page reads
 * 0 whether the file's blocks are cached or not.
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <fcntl.h>
#include <unistd.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <errno.h>

int main(void) {
    const char *p = "f.bin";
    int fd = open(p, O_RDWR|O_CREAT|O_TRUNC, 0644);
    char page[4096]; for (int i=0;i<4096;i++) page[i] = (char)i;
    for (int i=0;i<4;i++) if (write(fd, page, 4096) != 4096) return 2;
    fsync(fd);
    struct stat st; fstat(fd, &st);
    printf("st_dev %lu:%lu\n", (unsigned long)((st.st_dev>>8)&0xfff), (unsigned long)((st.st_dev>>32)&!0xfff));

    /* mapped but never touched: is mincore saying "resident"? */
    char *m = mmap(0, 4096, PROT_READ, MAP_PRIVATE, fd, 0);
    unsigned char v = 0xff;
    int r = mincore(m, 4096, &v);
    printf("fresh mapping, cached file: mincore ret=%d vec=%u (errno %d)\n", r, v, errno);
    munmap(m, 4096);

    /* fadvise DONTNEED, then mincore again on a fresh mapping */
    int adv = posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
    printf("posix_fadvise DONTNEED ret=%d\n", adv);
    m = mmap(0, 4096, PROT_READ, MAP_PRIVATE, fd, 0);
    v = 0xff;
    r = mincore(m, 4096, &v);
    printf("after DONTNEED, fresh mapping: mincore ret=%d vec=%u\n", r, v);
    munmap(m, 4096);

    /* and what does the page table think? after touching it, mincore must say 1 */
    m = mmap(0, 4096, PROT_READ, MAP_PRIVATE, fd, 0);
    volatile char c = m[0];
    (void)c;
    v = 0xff; r = mincore(m, 4096, &v);
    printf("after touching: mincore ret=%d vec=%u\n", r, v);
    munmap(m, 4096);
    return 0;
}
