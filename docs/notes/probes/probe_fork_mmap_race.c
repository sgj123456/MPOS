/*
 * Does a process's address-space copy survive a concurrent placement?
 *
 * The question, for the two doors MPOS's placement lock (§8.0.57) does not
 * cover: a `fork` while another thread of the group maps and unmaps, and an
 * `exec` while a sibling does the same. The invariant a child (and the new
 * image) must see is the same one: its `/proc/self/maps` is a partition - no
 * address is described twice, every line has start < end - and it can still
 * place a mapping of its own.
 *
 * Measured on Linux 7.3.6-arch1-2, 2026-12-14:
 *
 *   fork: 64 children, 64 consistent
 *   exec: new image consistent, mapping served
 *
 * Linux serializes both against `mmap_lock` (write for `dup_mmap`/`exec_mmap`);
 * the reading is that the invariant holds from the child's side while the
 * parent's other thread places at full speed.
 *
 * Build: cc -O0 -pthread -o probe_fork_mmap_race probe_fork_mmap_race.c
 * Run:   ./probe_fork_mmap_race
 */
#define _GNU_SOURCE
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define LEN (64 * 1024)
#define CHILDREN 64

static atomic_int stop;

static void *placer(void *arg)
{
    (void)arg;
    while (!atomic_load(&stop)) {
        void *p = mmap(NULL, LEN, PROT_READ | PROT_WRITE,
                        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p != MAP_FAILED) {
            *(volatile char *)p = 1;
            munmap(p, LEN);
        }
    }
    return NULL;
}

/* Whether /proc/self/maps is a partition, and whether a mapping is served. */
static int consistent(void)
{
    FILE *f = fopen("/proc/self/maps", "r");
    if (!f)
        return 0;
    /* A proc file reports size 0, so read until EOF into a bounded buffer. */
    static char buf[256 * 1024];
    size_t got = 0, n;
    while (got < sizeof buf - 1 &&
           (n = fread(buf + got, 1, sizeof buf - 1 - got, f)) > 0)
        got += n;
    buf[got] = 0;
    fclose(f);

    unsigned long prev_end = 0;
    int lines = 0, ok = 1;
    for (char *line = buf; *line;) {
        char *nl = strchr(line, '\n');
        if (!nl)
            break;
        unsigned long start = 0, end = 0;
        if (sscanf(line, "%lx-%lx", &start, &end) == 2) {
            lines++;
            if (start >= end || start < prev_end)
                ok = 0;
            prev_end = end;
        }
        line = nl + 1;
    }
    if (!ok || lines == 0)
        return 0;

    void *p = mmap(NULL, LEN, PROT_READ | PROT_WRITE,
                    MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED)
        return 0;
    *(volatile char *)p = 1;
    munmap(p, LEN);
    return 1;
}

int main(int argc, char **argv)
{
    if (argc > 1 && strcmp(argv[1], "--child") == 0) {
        int ok = consistent();
        printf("exec: new image %s\n", ok ? "consistent, mapping served" : "INCONSISTENT");
        return ok ? 0 : 1;
    }

    pthread_t t;
    pthread_create(&t, NULL, placer, NULL);
    usleep(20 * 1000);

    int made = 0, good = 0;
    for (int i = 0; i < CHILDREN; i++) {
        pid_t pid = fork();
        if (pid == 0)
            _exit(consistent() ? 0 : 1);
        if (pid < 0)
            break;
        int status = 0;
        if (waitpid(pid, &status, 0) < 0)
            break;
        made++;
        if (WIFEXITED(status) && WEXITSTATUS(status) == 0)
            good++;
    }
    atomic_store(&stop, 1);
    pthread_join(t, NULL);
    printf("fork: %d children, %d consistent\n", made, good);
    fflush(stdout);
    if (made != CHILDREN || good != made)
        return 1;

    /* The exec half: the placer runs in a sibling; the main thread replaces
     * the image. `de_thread` ends the sibling before the new space is
     * installed, so the image must see a clean, working address space. */
    atomic_store(&stop, 0);
    pthread_create(&t, NULL, placer, NULL);
    usleep(20 * 1000);
    char child[32];
    snprintf(child, sizeof child, "--child");
    execl("/proc/self/exe", "probe_fork_mmap_race", child, (char *)NULL);
    perror("execl");
    return 1;
}
