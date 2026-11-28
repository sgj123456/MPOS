/*
 * `/proc/<pid>/task/<tid>/children`: whose children are they, and what does a
 * task's record call its parent?
 *
 * Item 64 landed a thread's own `/proc/<tid>` and, with it, named one file its
 * two spellings disagree about by *ownership*: `children`. This kernel answers
 * the *process's* children through every tid's directory (`child_ids` filters
 * the task table by `ppid`), and its `status`'s `PPid` (and `stat`'s field 4,
 * and `getppid`) report the *slot* of the task that forked the child - which
 * for a thread that forked is a tid, where Linux reports the group.
 *
 * The questions, all asked of a live thread fork beside a leader fork:
 *
 *   * which spellings carry `children` at all - `/proc/<pid>/children`,
 *     `/proc/<tid>/children`, `/proc/<pid>/task/<tid>/children`?
 *   * a child forked by the *leader* and one forked by a *thread*: which
 *     `task/<tid>/children` lists each, and does a plain `pthread_create`d
 *     thread appear in its leader's list at all?
 *   * the file's exact bytes: what a list of none, of one and of two children
 *     is, and whether an exited-but-unreaped child stays on it;
 *   * the child's own record: `status`'s `PPid`, `stat`'s field 4, and what
 *     `getppid(2)` answers inside the child itself;
 *   * after the forking thread *exits*, where the child's parent goes - the
 *     group leader, or init - measured from both ends;
 *   * and the notification half of the same link: a thread's death and a
 *     `fork` child's death, each with `SIGCHLD` blocked, so a record that was
 *     queued can be seen in `sigpending(2)`.
 *
 * Build: cc -O0 -g -o probe_children_owner probe_children_owner.c -lpthread
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

/* Eight rotating scratch buffers, so a printf with several readers in it is
 * not reading what the reader before it wrote. */
static char *slurp(const char *path, size_t *len) {
    static char bufs[8][16384];
    static int which;
    char *buf = bufs[which];
    which = (which + 1) % 8;
    int fd = open(path, O_RDONLY);
    if (fd < 0) return NULL;
    ssize_t got = read(fd, buf, 16383);
    close(fd);
    if (got < 0) return NULL;
    buf[got] = 0;
    if (len) *len = (size_t)got;
    return buf;
}

/* Field `n` (1-based, as proc(5) numbers them) out of a `stat`-shaped file.
 * Field 2 is the parenthesised `comm`, which may itself contain spaces and
 * parentheses, so the delimiter is the *last* ')'. */
static long field_of(const char *path, int n) {
    char *buf = slurp(path, NULL);
    if (!buf) return -1;
    if (n == 1) return strtol(buf, NULL, 10);
    char *z = strrchr(buf, ')');
    if (!z) return -1;
    char *p = z + 1;
    int index = 2;
    while (index < n) {
        p = strchr(p, ' ');
        if (!p) return -1;
        while (*p == ' ') p++;
        index++;
    }
    return strtol(p, NULL, 10);
}

/* One named line of a `status`-shaped file, tab trimmed. Copies, because the
 * caller may hold several of these at once. */
static const char *status_line(const char *path, const char *key, char *out,
                               size_t cap) {
    char *buf = slurp(path, NULL);
    if (!buf) return NULL;
    size_t klen = strlen(key);
    for (char *line = buf, *nl; line && *line; line = nl ? nl + 1 : NULL) {
        nl = strchr(line, '\n');
        if (nl) *nl = 0;
        if (!strncmp(line, key, klen) && line[klen] == ':') {
            const char *v = line + klen + 1;
            while (*v == '\t' || *v == ' ') v++;
            snprintf(out, cap, "%s", v);
            return out;
        }
    }
    snprintf(out, cap, "(no such line)");
    return out;
}

/* The `children` file of `path`, as text: the pid list, or the errno. */
static void show_children(const char *label, const char *path) {
    size_t len = 0;
    char *buf = slurp(path, &len);
    if (!buf) {
        printf("  %-46s open -> %s\n", label, strerror(errno));
        return;
    }
    printf("  %-46s = [", label);
    for (size_t i = 0; i < len; i++)
        putchar(buf[i] == '\n' ? ']' : buf[i]);
    if (len == 0 || buf[len - 1] != '\n') printf("]");
    printf("\n");
}

/* The same, with every byte spelled out - which is the half a `%s` view hides:
 * Linux's file is `<pid> ` per child, with nothing at all for none. */
static void show_bytes(const char *label, const char *path) {
    size_t len = 0;
    char *buf = slurp(path, &len);
    if (!buf) {
        printf("  %-46s open -> %s\n", label, strerror(errno));
        return;
    }
    printf("  %-46s = \"", label);
    for (size_t i = 0; i < len; i++) {
        if (buf[i] == '\n')
            printf("\\n");
        else if (buf[i] == ' ')
            printf("<sp>");
        else
            putchar(buf[i]);
    }
    printf("\" (%zu bytes)\n", len);
}

static void show_field(const char *label, const char *path, int n) {
    long v = field_of(path, n);
    if (v < 0 && access(path, R_OK) != 0) {
        printf("  %-46s open -> %s\n", label, strerror(errno));
        return;
    }
    printf("  %-46s = %ld\n", label, v);
}

/* A child of this probe: it answers `getppid()` on request, and exits when its
 * request pipe is closed. The request/reply pair is what lets the *same* child
 * be asked again after the forking thread has gone. */
struct child {
    int req[2];
    int rep[2];
};

static void child_loop(struct child *c) {
    for (;;) {
        char cmd;
        ssize_t n = read(c->req[0], &cmd, 1);
        if (n <= 0) _exit(0);
        char buf[64];
        int len = snprintf(buf, sizeof buf, "%d %d", (int)getpid(),
                           (int)getppid());
        if (write(c->rep[1], buf, (size_t)len) < 0) _exit(1);
    }
}

/* Ask the child for its own pid and its `getppid()`. */
static void ask(struct child *c, const char *label, pid_t *pid, pid_t *ppid) {
    char cmd = 'g';
    if (write(c->req[1], &cmd, 1) < 0) {
        printf("  %-46s write -> %s\n", label, strerror(errno));
        return;
    }
    char buf[64];
    ssize_t n = read(c->rep[0], buf, sizeof buf - 1);
    if (n <= 0) {
        printf("  %-46s read -> %s\n", label, strerror(errno));
        return;
    }
    buf[n] = 0;
    int p = 0, q = 0;
    sscanf(buf, "%d %d", &p, &q);
    if (pid) *pid = p;
    if (ppid) *ppid = q;
    printf("  %-46s = pid %d, getppid %d\n", label, p, q);
}

static struct child ch_a, ch_b, ch_c;
static volatile pid_t child_a, child_b, child_c;
static volatile pid_t thread_tid;
static volatile pid_t thread_ppid;
static volatile int thread_go;

static int make_pipe(int p[2], const char *what) {
    if (pipe(p) != 0) {
        fprintf(stderr, "pipe(%s): %s\n", what, strerror(errno));
        return -1;
    }
    return 0;
}

/* Close the pipes a forked child must not hold: a reader left holding its own
 * write end never sees EOF, and a child spawned by a thread inherits the
 * thread's copy of everything. */
static void child_sheds(struct child *mine, struct child *other) {
    close(mine->req[1]);
    close(other->req[1]);
    close(other->rep[0]);
}

static void *thread_fn(void *arg) {
    (void)arg;
    thread_tid = (pid_t)syscall(SYS_gettid);
    /* What a *thread* answers when asked for its parent - the same question
     * its `PPid` field answers, asked through the call. */
    thread_ppid = getppid();
    pid_t c = fork();
    if (c == 0) {
        child_sheds(&ch_b, &ch_a);
        child_loop(&ch_b);
        _exit(0);
    }
    child_b = c;
    while (!thread_go) usleep(500);
    return NULL; /* the thread exits here, leaving its child behind */
}

static void wait_alive(volatile pid_t *slot) {
    for (int i = 0; i < 2000 && *slot == 0; i++) usleep(500);
}

/* Whether a record was queued for this process while `body` ran, with
 * `SIGCHLD` blocked so nothing is delivered. Polled for up to 200 ms rather
 * than read once: the death and the queueing are two events, and a single
 * sleep is a race the machine may lose. */
static int sigchld_was_queued(void (*body)(void)) {
    sigset_t one, old, pending;
    sigemptyset(&one);
    sigaddset(&one, SIGCHLD);
    sigprocmask(SIG_BLOCK, &one, &old);
    body();
    int queued = 0;
    for (int i = 0; i < 40 && !queued; i++) {
        usleep(5000);
        sigpending(&pending);
        queued = sigismember(&pending, SIGCHLD) == 1;
    }
    if (queued) {
        /* Drain it, or the next scenario reads the last one's record. */
        struct timespec zero = {0, 0};
        sigtimedwait(&one, NULL, &zero);
    }
    sigprocmask(SIG_SETMASK, &old, NULL);
    return queued;
}

/* A thread that does nothing but end - and *not* `thread_fn`, which forks a
 * child of its own and parks for the fixture's go-ahead. */
static void *bare_thread(void *arg) {
    (void)arg;
    return NULL;
}

static void spawn_and_join_a_thread(void) {
    pthread_t th;
    if (pthread_create(&th, NULL, bare_thread, NULL) == 0) pthread_join(th, NULL);
}

/* Fork a child that exits, and *do not reap it*: the corpse is what the
 * pending bit is about, and a reap is the other end of the same record. */
static volatile pid_t pending_fork;

static void fork_a_child_and_leave_it(void) {
    pid_t p = fork();
    if (p == 0) _exit(0);
    pending_fork = p;
    usleep(20000);
}

int main(void) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    pid_t leader = (pid_t)syscall(SYS_gettid);
    printf("leader tid %d, its own parent %d\n", (int)leader, (int)getppid());

    if (make_pipe(ch_a.req, "a.req") || make_pipe(ch_a.rep, "a.rep") ||
        make_pipe(ch_b.req, "b.req") || make_pipe(ch_b.rep, "b.rep") ||
        make_pipe(ch_c.req, "c.req") || make_pipe(ch_c.rep, "c.rep"))
        return 1;

    /* (1) Two children of the leader, so a two-entry list can be read. */
    pid_t a = fork();
    if (a == 0) {
        child_sheds(&ch_a, &ch_b);
        close(ch_c.req[1]);
        close(ch_c.rep[0]);
        child_loop(&ch_a);
        _exit(0);
    }
    child_a = a;
    pid_t c = fork();
    if (c == 0) {
        close(ch_c.req[1]);
        close(ch_a.req[1]);
        close(ch_b.req[1]);
        close(ch_a.rep[0]);
        close(ch_b.rep[0]);
        child_loop(&ch_c);
        _exit(0);
    }
    child_c = c;

    /* (2) A child of a *non-leader thread*. */
    pthread_t th;
    if (pthread_create(&th, NULL, thread_fn, NULL) != 0) {
        fprintf(stderr, "pthread_create failed\n");
        return 1;
    }
    wait_alive(&child_b);
    printf("thread tid %d (getppid %d), its child %d; leader's children %d, %d\n",
           (int)thread_tid, (int)thread_ppid, (int)child_b, (int)a, (int)c);

    /* The children files, all spellings. */
    char p[256];
    printf("\n-- while the forking thread is alive --\n");
    show_children("/proc/<pid>/children (the leader)",
                  (snprintf(p, sizeof p, "/proc/%d/children", (int)leader), p));
    show_children("/proc/<tid>/children (the forking thread)",
                  (snprintf(p, sizeof p, "/proc/%d/children", (int)thread_tid),
                   p));
    show_children("/proc/<pid>/task/<leader>/children",
                  (snprintf(p, sizeof p, "/proc/%d/task/%d/children",
                            (int)leader, (int)leader),
                   p));
    show_children("/proc/<pid>/task/<thread>/children",
                  (snprintf(p, sizeof p, "/proc/%d/task/%d/children",
                            (int)leader, (int)thread_tid),
                   p));

    /* The exact bytes, and the empty list. */
    printf("\n-- the file's bytes --\n");
    show_bytes("the leader's, two children",
               (snprintf(p, sizeof p, "/proc/%d/task/%d/children", (int)leader,
                         (int)leader),
                p));
    show_bytes("the thread's, one child",
               (snprintf(p, sizeof p, "/proc/%d/task/%d/children", (int)leader,
                         (int)thread_tid),
                p));
    show_bytes("a task with no children (child B's own)",
               (snprintf(p, sizeof p, "/proc/%d/task/%d/children", (int)child_b,
                         (int)child_b),
                p));

    /* A child that has exited but has not been reaped. */
    printf("\n-- a zombie child --\n");
    int ready[2];
    if (make_pipe(ready, "ready") != 0) return 1;
    pid_t z = fork();
    if (z == 0) {
        close(ready[0]);
        if (write(ready[1], "x", 1) < 0) _exit(1);
        _exit(0);
    }
    close(ready[1]);
    char one;
    if (read(ready[0], &one, 1) != 1) printf("  (the child never reported)\n");
    close(ready[0]);
    usleep(20000);
    show_bytes("the leader's, with an unreaped corpse",
               (snprintf(p, sizeof p, "/proc/%d/task/%d/children", (int)leader,
                         (int)leader),
                p));
    int zstatus = 0;
    waitpid(z, &zstatus, 0);
    show_bytes("and after the reap",
               (snprintf(p, sizeof p, "/proc/%d/task/%d/children", (int)leader,
                         (int)leader),
                p));

    /* The child's own record, and its own `getppid`. */
    char q[256];
    printf("\n-- the child of the leader --\n");
    pid_t apid = 0, appid = 0;
    ask(&ch_a, "child A: getppid", &apid, &appid);
    snprintf(q, sizeof q, "/proc/%d/stat", (int)a);
    show_field("child A: stat field 4 (ppid)", q, 4);
    {
        char v[128];
        snprintf(q, sizeof q, "/proc/%d/status", (int)a);
        printf("  %-46s = %s\n", "child A: status PPid",
               status_line(q, "PPid", v, sizeof v));
    }

    printf("\n-- the child of the thread --\n");
    pid_t bpid = 0, bppid = 0;
    ask(&ch_b, "child B: getppid", &bpid, &bppid);
    snprintf(q, sizeof q, "/proc/%d/stat", (int)child_b);
    show_field("child B: stat field 4 (ppid)", q, 4);
    {
        char v[128];
        snprintf(q, sizeof q, "/proc/%d/status", (int)child_b);
        printf("  %-46s = %s\n", "child B: status PPid",
               status_line(q, "PPid", v, sizeof v));
    }

    /* The forking thread's own record: what does a thread call its parent? */
    printf("\n-- the forking thread's own record --\n");
    {
        char v[128];
        snprintf(q, sizeof q, "/proc/%d/status", (int)thread_tid);
        printf("  %-46s = %s\n", "thread: status PPid",
               status_line(q, "PPid", v, sizeof v));
    }
    snprintf(q, sizeof q, "/proc/%d/stat", (int)thread_tid);
    show_field("thread: stat field 4 (ppid)", q, 4);
    printf("  %-46s = %d\n", "thread: getppid(2) inside the thread",
           (int)thread_ppid);

    /* (3) The notification half of the link, with `SIGCHLD` blocked - and in a
     * child of its own, because the mask is *per thread*: a live sibling that
     * does not block it takes the delivery, and this thread's `sigpending(2)`
     * cannot see a record that went to the sibling. Measured the hard way:
     * the same two scenarios in the threaded process answer "no", and "yes"
     * for the fork one in a single-threaded child. */
    printf("\n-- who is notified (SIGCHLD blocked, one thread under it) --\n");
    fflush(stdout);
    pid_t watcher = fork();
    if (watcher == 0) {
        printf("  %-46s = %s\n", "a fork child's death queues SIGCHLD",
               sigchld_was_queued(fork_a_child_and_leave_it) ? "yes" : "no");
        printf("  %-46s = %s\n", "a thread's death queues SIGCHLD",
               sigchld_was_queued(spawn_and_join_a_thread) ? "yes" : "no");
        int sink = 0;
        waitpid(-1, &sink, 0); /* the fork scenario's unreaped corpse */
        _exit(0);
    }
    {
        int sink = 0;
        waitpid(watcher, &sink, 0);
    }

    /* (4) Whose child is it, for `wait`? The thread that forked child B is
     * still alive here, so this is the reading the pin needs: the *group*
     * cannot collect it. */
    printf("\n-- whose child is the thread's child, for wait(2) --\n");
    {
        int status = 0;
        errno = 0;
        pid_t got = waitpid((pid_t)child_b, &status, WNOHANG);
        printf("  %-46s = %d (errno %d, %s)\n",
               "the leader's waitpid(child B, WNOHANG)", (int)got, errno,
               got == -1 ? strerror(errno) : "no error");
    }

    /* (4) The forking thread goes; where does its child's parent go? */
    thread_go = 1;
    pthread_join(th, NULL);
    for (int i = 0; i < 2000 && kill((pid_t)thread_tid, 0) == 0; i++) usleep(500);
    printf("\n-- after the forking thread (%d) exited --\n", (int)thread_tid);
    show_bytes("the leader's children, the corpse adopted",
               (snprintf(p, sizeof p, "/proc/%d/task/%d/children", (int)leader,
                         (int)leader),
                p));
    ask(&ch_b, "child B: getppid", &bpid, &bppid);
    snprintf(q, sizeof q, "/proc/%d/stat", (int)child_b);
    show_field("child B: stat field 4 (ppid)", q, 4);
    {
        char v[128];
        snprintf(q, sizeof q, "/proc/%d/status", (int)child_b);
        printf("  %-46s = %s\n", "child B: status PPid",
               status_line(q, "PPid", v, sizeof v));
    }

    /* Release every child: closing their request pipes is the exit order. */
    close(ch_a.req[1]);
    close(ch_b.req[1]);
    close(ch_c.req[1]);
    close(ch_a.rep[0]);
    close(ch_b.rep[0]);
    close(ch_c.rep[0]);
    int status = 0;
    waitpid((pid_t)child_a, &status, 0);
    waitpid((pid_t)child_b, &status, 0);
    waitpid((pid_t)child_c, &status, 0);
    printf("\nall three children reaped\n");
    return 0;
}
