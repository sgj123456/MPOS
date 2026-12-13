// probe_aio_context_lifetime.c - does Linux free a POSIX-AIO context when its
// holder exits, and when it execs?
//
// The reading is /proc/sys/fs/aio-nr, the machine-wide count of events in live
// contexts (fs/aio.c's `aio_nr`). A context is created with io_setup(512), so
// the counter moves by 512 while it lives and the same amount comes back when
// the context dies. That is the observation our `vfs::aio` table has to repeat:
// its own table is machine-wide and capped at eight contexts, so a context that
// outlives its holder is a facility used up for the rest of the boot.
//
// Build: cc -O2 -o probe_aio_context_lifetime probe_aio_context_lifetime.c
// Run:   ./probe_aio_context_lifetime

#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

typedef unsigned long aio_context_t;

static long aio_nr(void) {
    FILE *f = fopen("/proc/sys/fs/aio-nr", "r");
    long n = -1;
    if (f) {
        if (fscanf(f, "%ld", &n) != 1)
            n = -1;
        fclose(f);
    }
    return n;
}

static int setup(aio_context_t *ctx, unsigned nr) {
    long r = syscall(SYS_io_setup, nr, ctx);
    if (r < 0) {
        fprintf(stdout, "io_setup(%u) failed: errno=%d\n", nr, errno);
        return -1;
    }
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);

    if (argc > 2 && strcmp(argv[1], "after-exec") == 0) {
        long before = strtol(argv[2], NULL, 10);
        long now = aio_nr();
        printf("after-exec aio-nr=%ld (freed-by-exec=%s)\n", now,
               now == before ? "yes" : "no");
        return 0;
    }

    long base = aio_nr();
    printf("aio-nr before=%ld\n", base);

    // 1. A child creates a 512-event context and exits without io_destroy.
    pid_t p = fork();
    if (p == 0) {
        aio_context_t ctx = 0;
        if (setup(&ctx, 512) != 0)
            _exit(2);
        printf("child alive aio-nr=%ld (delta=%ld)\n", aio_nr(), aio_nr() - base);
        _exit(0);
    }
    int status = 0;
    waitpid(p, &status, 0);
    long after_child = aio_nr();
    printf("after-child-exit aio-nr=%ld (reclaimed=%s)\n", after_child,
           after_child == base ? "yes" : "no");

    // 2. This process creates one, then replaces its image: the mm goes, so
    //    Linux's exit_aio should take the context with it.
    aio_context_t ctx = 0;
    if (setup(&ctx, 512) != 0)
        return 1;
    char base_arg[32];
    snprintf(base_arg, sizeof base_arg, "%ld", base);
    long armed = aio_nr();
    printf("before-exec aio-nr=%ld (delta=%ld)\n", armed, armed - base);
    execl(argv[0], argv[0], "after-exec", base_arg, (char *)0);
    perror("execl");
    return 1;
}
