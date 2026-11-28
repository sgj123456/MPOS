// Three byte-level questions the two files' implementation has to answer.
//
//   1  Is `smaps_rollup`'s header's `[rollup]` in the same column a `maps`
//      line's name is, and does it print the same prefix columns?
//   2  Which fields does `smaps` print that `smaps_rollup` does not, and the
//      other way round - read off the two files rather than from memory.
//   3  How does `numa_maps` escape a path that carries a space, a tab, a
//      newline and a backslash.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#define PAGE 4096

int main(void) {
    // 1 and 2: one file mapping, then read both files.
    int fd = open("/home/mp/mpos/.workbuddy/probe_rollup.bin", O_RDWR | O_CREAT | O_TRUNC, 0600);
    char *buf = calloc(1, 8 * PAGE);
    memset(buf, 'z', 8 * PAGE);
    if (write(fd, buf, 8 * PAGE) != 8 * PAGE) perror("write");
    free(buf);
    fsync(fd);
    char *m = mmap(NULL, 8 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    m[0] = 1;

    printf("== smaps: every distinct field label, in file order ==\n");
    {
        FILE *f = fopen("/proc/self/smaps", "r");
        char line[4096];
        char seen[64][64];
        int n = 0;
        while (fgets(line, sizeof line, f)) {
            char *colon = strchr(line, ':');
            if (!colon || strchr(line, '-')) continue;
            char label[64];
            snprintf(label, sizeof label, "%.*s", (int)(colon - line + 1), line);
            int known = 0;
            for (int i = 0; i < n; i++)
                if (!strcmp(seen[i], label)) known = 1;
            if (!known && n < 64) {
                snprintf(seen[n], sizeof seen[0], "%s", label);
                n++;
            }
        }
        fclose(f);
        for (int i = 0; i < n; i++) printf("  %s", seen[i]);
        printf("\n  (%d distinct)\n", n);
    }

    printf("== smaps_rollup: header, with the column of the name ==\n");
    {
        FILE *f = fopen("/proc/self/smaps_rollup", "r");
        char line[4096];
        if (fgets(line, sizeof line, f)) {
            line[strcspn(line, "\n")] = 0;
            printf("  [%s]\n", line);
            printf("  len=%zu, index of '['=%ld\n", strlen(line),
                   (long)(strchr(line, '[') - line));
        }
        fclose(f);
    }
    printf("== maps: the column of one name, for the comparison ==\n");
    {
        FILE *f = fopen("/proc/self/maps", "r");
        char line[4096];
        int shown = 0;
        while (fgets(line, sizeof line, f) && shown < 2) {
            char *nl = strchr(line, '\n');
            if (nl) *nl = 0;
            char *sp = strstr(line, " 0 ");
            if (sp && sp[3]) {
                printf("  len-before-name=%ld [%s]\n", (long)(sp + 3 - line), line);
                shown++;
            }
        }
        fclose(f);
    }

    // 3: a path carrying all four characters `seq_file_path` escapes.
    printf("== numa_maps: escaping ==\n");
    {
        const char *names[] = {"esc space.bin", "esc\ttab.bin", "esc\\back.bin"};
        for (int i = 0; i < 3; i++) {
            char path[512];
            snprintf(path, sizeof path, "/home/mp/mpos/.workbuddy/%s", names[i]);
            int f2 = open(path, O_RDWR | O_CREAT | O_TRUNC, 0600);
            char *b2 = calloc(1, PAGE);
            memset(b2, 'q', PAGE);
            if (write(f2, b2, PAGE) != PAGE) perror("write");
            free(b2);
            fsync(f2);
            char *mm = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, f2, 0);
            mm[0] = 1;
            FILE *fp = fopen("/proc/self/numa_maps", "r");
            char line[8192];
            while (fgets(line, sizeof line, fp)) {
                char *nl = strchr(line, '\n');
                if (nl) *nl = 0;
                if (strstr(line, "esc")) {
                    // Print the raw bytes with escapes made visible.
                    printf("  raw: ");
                    for (char *p = line; *p; p++) {
                        if (*p == '\\') printf("<BS>");
                        else if (*p == '\t') printf("<TAB>");
                        else printf("%c", *p);
                    }
                    printf("\n");
                }
            }
            fclose(fp);
        }
    }
    return 0;
}
