/*
 * What does Linux answer when an operation that *splits* a description cannot
 * get one - and is `max_map_count` charged for splits, or only for additions?
 *
 * This is the measurement behind `docs/BUGS.md` BUG-013's second half. The
 * kernel asks `vma_count_reached()` only on the `mmap` path that *adds* a
 * description; `mprotect`, `munmap` and `mlock` split existing ones through
 * `VmaTable::split_out`, and a split of a middle range takes one description
 * out and inserts **two**. If Linux charges a split against `max_map_count`
 * the answer is visible on a real machine and there is a number to copy; if
 * it does not, the kernel's own split still needs the *heap* room, and this
 * probe says whether Linux refuses the call or lets it through.
 *
 *   cc -O0 -o probe-split-limit probe-split-limit.c
 *   ./probe-split-limit
 *
 * Needs: nothing but Linux. `/proc/sys/vm/max_map_count` is written and
 * restored; a process without the privilege to write it says so and skips that
 * half.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define PAGE 4096UL
static const char *SYSCTL = "/proc/sys/vm/max_map_count";

static int read_count(unsigned long *out)
{
    FILE *f = fopen(SYSCTL, "r");
    if (!f) return -1;
    if (fscanf(f, "%lu", out) != 1) {
        fclose(f);
        return -1;
    }
    fclose(f);
    return 0;
}

static int write_count(unsigned long v)
{
    FILE *f = fopen(SYSCTL, "w");
    if (!f) return -1;
    fprintf(f, "%lu\n", v);
    fclose(f);
    return 0;
}

/* Map one big range, then split it with `mprotect` on a single page in the
 * middle: a split takes the description out and puts two back, so a table at
 * the ceiling has no room for the pair. Prints Linux's answer. */
static void split_at_the_ceiling(void)
{
    unsigned long cap = 0;
    if (read_count(&cap) != 0) {
        printf("=== SPLIT: cannot read %s (errno %d); skipping\n", SYSCTL, errno);
        return;
    }
    unsigned long small = 3; /* one description, then a split needs two more slots */
    printf("=== SPLIT: max_map_count was %lu, setting it to %lu\n", cap, small);
    if (write_count(small) != 0) {
        printf("=== SPLIT: cannot write %s (errno %d %s); skipping\n",
               SYSCTL, errno, strerror(errno));
        return;
    }
    /* Fill one description up to a small ceiling: three one-page mappings. */
    void *pages[3];
    unsigned long made = 0;
    for (; made < 3; made++) {
        pages[made] = mmap(NULL, PAGE, PROT_READ | PROT_WRITE,
                           MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (pages[made] == MAP_FAILED) break;
    }
    printf("=== SPLIT: %lu mapping(s) made at the ceiling\n", made);

    /* Now split one of them with a single-page `mprotect` in its middle. */
    if (made >= 1) {
        void *p = pages[0];
        int rc = mprotect(p, PAGE / 2, PROT_READ);
        printf("=== SPLIT: mprotect over half a page answered %d (errno %d %s)\n",
               rc, rc ? errno : 0, rc ? strerror(errno) : "success");
        /* A whole-page PROT_NONE in the middle of a two-page range forces the
         * description to split into two. */
        void *q = mmap(NULL, 2 * PAGE, PROT_READ | PROT_WRITE,
                       MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (q != MAP_FAILED) {
            int rc2 = mprotect(q, PAGE, PROT_NONE);
            printf("=== SPLIT: mprotect a one-page hole inside a two-page range answered %d (errno %d %s)\n",
                   rc2, rc2 ? errno : 0, rc2 ? strerror(errno) : "success");
        } else {
            printf("=== SPLIT: the two-page range could not be made (errno %d)\n", errno);
        }
    }
    for (unsigned long i = 0; i < made; i++) munmap(pages[i], PAGE);
    /* Restore the host's own value - the probe is the only writer. */
    if (write_count(cap) != 0) {
        printf("=== SPLIT: could not restore %lu (errno %d)\n", cap, errno);
    } else {
        printf("=== SPLIT: restored max_map_count to %lu\n", cap);
    }
}

/* The ceiling itself: how many descriptions a process may add, and what the
 * answer is one past it. Measured so the number this kernel gates on stays
 * the tree's own reading rather than a remembered one. */
static void additions_at_the_ceiling(void)
{
    unsigned long cap = 0;
    if (read_count(&cap) != 0) {
        printf("=== ADD: cannot read %s (errno %d); skipping\n", SYSCTL, errno);
        return;
    }
    void **p = calloc(cap + 2, sizeof(void *));
    if (!p) return;
    unsigned long made = 0;
    for (; made < cap + 1; made++) {
        p[made] = mmap(NULL, PAGE, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p[made] == MAP_FAILED) break;
    }
    printf("=== ADD: %lu made, then mmap answered %s at index %lu\n",
           made, made < cap + 1 ? "a mapping" : "MAP_FAILED", made);
    for (unsigned long i = 0; i < made; i++) munmap(p[i], PAGE);
    free(p);
}

int main(void)
{
    printf("=== probe-split-limit, Linux %s\n", "7.3.6");
    additions_at_the_ceiling();
    split_at_the_ceiling();
    return 0;
}
