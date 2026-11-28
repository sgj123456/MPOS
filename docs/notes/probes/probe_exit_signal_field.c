/*
 * `/proc/<pid>/stat`'s field 38, `exit_signal`: what a task's own record says.
 *
 * `clone`'s low byte is the signal a child's death should report, and Linux
 * stores it on the task (`p->exit_signal`) - so the same byte item 50 read at
 * the *waiting* end and item 59 at the *dying* end is also a field of the
 * task's own record, and `/proc/<pid>/stat` prints it. This kernel's array
 * carries the constant `17`, i.e. the byte no task but a `fork`'s child was
 * born under, which is a report a `ps` or a supervisor reads.
 *
 * The questions a kernel cannot guess, all asked of a live record and of a
 * zombie's:
 *
 *   * the byte `fork` gives (SIGCHLD, 17) and the two a raw `clone` gives (0,
 *     and SIGTERM's 15);
 *   * what a **thread** reports - Linux forces `exit_signal` away for a task
 *     created with `CLONE_THREAD` (`clone`'s own `if (clone_flags &
 *     CLONE_THREAD) p->exit_signal = -1;`), so the field is a *signed* word
 *     and a second number appears that no byte can carry;
 *   * whether the group *leader* of a threaded process is also -1 (it is not:
 *     it is the process, and its own byte stands);
 *   * what `/proc/<pid>/status` says, which is the file the roadmap's own
 *     sentence names - if it has no such line at all, that is worth knowing
 *     before the wrong file is changed;
 *   * whether the thread spelling `/proc/<pid>/task/<tid>/stat` agrees with
 *     the process spelling for the leader;
 *   * and whether a **zombie** keeps the byte (a `ps` reading a corpse).
 *
 * Build: cc -O0 -g -o probe_exit_signal_field probe_exit_signal_field.c -lpthread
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
#include <sys/wait.h>
#include <unistd.h>

/* Field `n` (1-based, as proc(5) numbers them) out of `path`. */
static int field_of(const char *path, int n, char *out, size_t cap) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) return -1;
    static char buf[8192];
    ssize_t got = read(fd, buf, sizeof buf - 1);
    close(fd);
    if (got <= 0) return -1;
    buf[got] = 0;
    /* The comm field is parenthesised and may contain spaces: start after the
     * last ')'. */
    char *p = strrchr(buf, ')');
    p = p ? p + 2 : buf;
    int index = 3; /* `p` already points at field 3 */
    while (index < n) {
        p = strchr(p, ' ');
        if (!p) return -1;
        p++;
        index++;
    }
    char *end = strchr(p, ' ');
    size_t len = end ? (size_t)(end - p) : strlen(p);
    while (len && (p[len - 1] == '\n' || p[len - 1] == '\0')) len--;
    if (len >= cap) len = cap - 1;
    memcpy(out, p, len);
    out[len] = 0;
    return 0;
}

static int field38(const char *path, long *out) {
    char word[64];
    if (field_of(path, 38, word, sizeof word) != 0) return -1;
    char *end;
    *out = strtol(word, &end, 10);
    return *end == 0 ? 0 : -1;
}

/* Does `path` carry an `exit_signal` line at all? */
static int has_exit_signal_line(const char *path) {
    FILE *f = fopen(path, "r");
    if (!f) return -1;
    char line[256];
    int found = 0;
    while (fgets(line, sizeof line, f)) {
        if (strncmp(line, "exit_signal", 11) == 0) found = 1;
    }
    fclose(f);
    return found;
}

static void *thread_body(void *arg) {
    (void)arg;
    /* Stay alive until the main thread reads our record. */
    for (;;) sleep(1);
    return NULL;
}

/* A child born with the raw `clone` exit byte `byte`, holding still until its
 * parent is done with it. */
static pid_t raw_clone_child(int byte) {
    int fds[2];
    if (pipe(fds) != 0) return -1;
    long r = syscall(SYS_clone, (unsigned long)byte, 0UL, 0UL, 0UL, 0UL);
    if (r == 0) {
        close(fds[0]);
        char c = 'x';
        if (write(fds[1], &c, 1) != 1) _exit(9);
        for (;;) pause();
        _exit(0);
    }
    close(fds[1]);
    char c;
    if (read(fds[0], &c, 1) != 1) return -1;
    close(fds[0]);
    return (pid_t)r;
}

static void report(const char *what, long got, long want) {
    printf("%-46s got %4ld  want %3ld  %s\n", what, got, want,
           got == want ? "ok" : "DIVERGES");
}

int main(void) {
    char path[128];
    long v;

    /* 1. a fork's child: SIGCHLD's number. */
    pid_t forked = fork();
    if (forked == 0) { for (;;) pause(); }
    snprintf(path, sizeof path, "/proc/%d/stat", (int)forked);
    report("fork child: stat field 38", field38(path, &v) == 0 ? v : -1, 17);

    /* 2. the same child through the thread spelling. */
    snprintf(path, sizeof path, "/proc/%d/task/%d/stat", (int)forked, (int)forked);
    report("fork child: task/<tid>/stat field 38", field38(path, &v) == 0 ? v : -1, 17);

    /* 3. the status file, which the roadmap's sentence names. */
    snprintf(path, sizeof path, "/proc/%d/status", (int)forked);
    printf("%-46s line present: %d\n", "fork child: status has exit_signal", has_exit_signal_line(path));

    /* 4/5. raw clone bytes 0 and SIGTERM. */
    pid_t zero = raw_clone_child(0);
    snprintf(path, sizeof path, "/proc/%d/stat", (int)zero);
    report("clone(0) child: stat field 38", field38(path, &v) == 0 ? v : -1, 0);

    pid_t term = raw_clone_child(SIGTERM);
    snprintf(path, sizeof path, "/proc/%d/stat", (int)term);
    report("clone(SIGTERM) child: stat field 38", field38(path, &v) == 0 ? v : -1, SIGTERM);

    /* 6/7. a thread, and the leader that made it. */
    pthread_t th;
    pthread_create(&th, NULL, thread_body, NULL);
    sleep(1); /* let it reach the loop, so its record is a live thread's */
    snprintf(path, sizeof path, "/proc/%d/stat", (int)getpid());
    report("the reading process (a leader): field 38", field38(path, &v) == 0 ? v : -1, 17);

    /* Find the thread's tid by listing our own task directory. */
    snprintf(path, sizeof path, "/proc/%d/task", (int)getpid());
    DIR *dir = opendir(path);
    int thread_tid = -1;
    if (dir) {
        struct dirent *e;
        while ((e = readdir(dir))) {
            int id = atoi(e->d_name);
            if (id > 0 && id != (int)getpid()) thread_tid = id;
        }
        closedir(dir);
    }
    if (thread_tid > 0) {
        snprintf(path, sizeof path, "/proc/%d/task/%d/stat", (int)getpid(), thread_tid);
        report("a thread: task/<tid>/stat field 38", field38(path, &v) == 0 ? v : -1, -1);
        snprintf(path, sizeof path, "/proc/%d/stat", thread_tid);
        report("a thread named by its tid: field 38", field38(path, &v) == 0 ? v : -1, -1);
    } else {
        printf("a thread: not found in /proc/<pid>/task\n");
    }

    /* 8. a zombie keeps its byte. */
    pid_t dying = fork();
    if (dying == 0) _exit(0);
    waitpid(dying, NULL, WNOWAIT | WUNTRACED);
    sleep(1);
    snprintf(path, sizeof path, "/proc/%d/stat", (int)dying);
    char state[8] = "?";
    field_of(path, 3, state, sizeof state);
    report("a zombie child: stat field 38", field38(path, &v) == 0 ? v : -1, 17);
    printf("%-46s state=%s\n", "the same record", state);

    kill(forked, SIGKILL);
    kill(zero, SIGKILL);
    kill(term, SIGKILL);
    kill(dying, SIGKILL);
    return 0;
}
