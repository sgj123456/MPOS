/*
 * A thread's own `/proc/<tid>` directory: what Linux serves there, and how it
 * compares with the two spellings this kernel does serve (`/proc/<pid>` and
 * `/proc/<pid>/task/<tid>`).
 *
 * Item 63's pin found the gap from the other end: it claimed a thread's
 * `exit_signal` through `/proc/<pid>/task/<tid>/stat` and could not use
 * `/proc/<tid>/stat`, because this tree's `/proc` directory is a *leader*'s
 * (`pid_exists` asks `snapshot(pid).pid == pid`). `docs/uapi/` §5.2 named it
 * rather than fixing it, and named three things the fix turns on: `process_dir`
 * for a non-leader tid, the number a reader names such a task by, and the
 * `NSpid`-shaped fields whose first entry would be the tid's.
 *
 * The questions a kernel cannot guess, all asked of a live thread whose group
 * leader is alive beside it:
 *
 *   * is `/proc/<tid>` a directory at all, and is it the *same* directory as
 *     `/proc/<pid>/task/<tid>` (one inode, rather than two trees that agree)?
 *   * the whole name set under it, beside the leader's - because "the fix is
 *     the lookup and everything it lets through", so the set has to be known
 *     before the lookup is written;
 *   * the task-shaped fields: `stat`'s field 1 and field 38, and `status`'s
 *     `Name`/`Tgid`/`Pid`/`PPid` and the four `NS*` chains;
 *   * `comm`, which a thread may set for itself (`PR_SET_NAME`) - so a
 *     thread's own name and its leader's differ inside one process;
 *   * whether `readdir /proc` lists the tid at all;
 *   * the group-shaped files reached through the tid: `maps`, `fd`, `ns/pid`,
 *     `exe`, `cwd`, `cmdline`, `environ`, `task`, `statm`, `limits`;
 *   * `/proc/thread-self`, the name Linux hands a program that wants its own
 *     tid directory - read from *inside* the thread, which is the only place it
 *     means anything;
 *   * and the zombie shape: a thread that has exited while its leader lives,
 *     which is what is left of a tid whose owner is gone.
 *
 * Build: cc -O0 -g -o probe_tid_dir probe_tid_dir.c -lpthread
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/stat.h>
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

/* Field 3 is a state letter, not a number. */
static char field_char(const char *path, int n) {
    char *buf = slurp(path, NULL);
    if (!buf) return '?';
    char *z = strrchr(buf, ')');
    if (!z) return '?';
    char *p = z + 1;
    int index = 2;
    while (index < n) {
        p = strchr(p, ' ');
        if (!p) return '?';
        while (*p == ' ') p++;
        index++;
    }
    return *p;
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

static void show_status(const char *label, const char *path) {
    static const char *keys[] = {"Name",  "Tgid",   "Pid",    "PPid",
                                 "NStgid", "NSpid",  "NSpgid", "NSsid",
                                 "Threads"};
    printf("  %s\n", label);
    for (int i = 0; i < 9; i++) {
        char v[512];
        printf("    %-9s %s\n", keys[i], status_line(path, keys[i], v, sizeof v));
    }
}

static char *names[1024];
static int nnames;

static int namecmp(const void *a, const void *b) {
    return strcmp(*(const char *const *)a, *(const char *const *)b);
}

static int list_dir(const char *path) {
    nnames = 0;
    DIR *d = opendir(path);
    if (!d) return -errno;
    struct dirent *e;
    while ((e = readdir(d)) != NULL) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        if (nnames < 1024) names[nnames++] = strdup(e->d_name);
    }
    closedir(d);
    qsort(names, nnames, sizeof names[0], namecmp);
    return 0;
}

static void print_names(const char *label, const char *path) {
    int r = list_dir(path);
    if (r < 0) {
        printf("  %s: opendir -> %s\n", label, strerror(-r));
        return;
    }
    printf("  %s (%d entries):\n   ", label, nnames);
    for (int i = 0; i < nnames; i++) printf(" %s", names[i]);
    printf("\n");
}

static void show_ident(const char *label, const char *path, int follow) {
    struct stat st;
    int r = follow ? stat(path, &st) : lstat(path, &st);
    if (r != 0) {
        printf("  %-34s %s -> %s\n", label, follow ? "stat" : "lstat",
               strerror(errno));
        return;
    }
    printf("  %-34s %s -> dev %lu ino %-11lu mode 0%o\n", label,
           follow ? "stat " : "lstat", (unsigned long)st.st_dev,
           (unsigned long)st.st_ino, (unsigned)st.st_mode);
}

static void show_link(const char *label, const char *path) {
    char buf[4096];
    ssize_t got = readlink(path, buf, sizeof buf - 1);
    if (got < 0) {
        printf("  %-34s readlink -> %s\n", label, strerror(errno));
        return;
    }
    buf[got] = 0;
    printf("  %-34s -> %s\n", label, buf);
}

static void show_first(const char *label, const char *path, int maxcols) {
    char *buf = slurp(path, NULL);
    if (!buf) {
        printf("  %-34s read -> %s\n", label, strerror(errno));
        return;
    }
    printf("  %-34s = ", label);
    int shown = 0;
    for (char *p = buf; *p && shown < maxcols; p++, shown++)
        putchar(*p == '\n' ? '|' : *p);
    printf("%s\n", shown >= maxcols ? "..." : "");
}

static void line_count(const char *label, const char *path) {
    size_t len = 0;
    char *buf = slurp(path, &len);
    if (!buf) {
        printf("  %-34s read -> %s\n", label, strerror(errno));
        return;
    }
    int lines = 0;
    for (size_t i = 0; i < len; i++)
        if (buf[i] == '\n') lines++;
    printf("  %-34s %d lines\n", label, lines);
}

/* Two files, byte for byte - procfs hands each *open* its own inode, so an
 * inode comparison says nothing about whether two names answer the same text. */
static int same_file(const char *a, const char *b) {
    int fa = open(a, O_RDONLY);
    if (fa < 0) return 0;
    int fb = open(b, O_RDONLY);
    if (fb < 0) { close(fa); return 0; }
    static char ba[16384], bb[16384];
    ssize_t na = read(fa, ba, sizeof ba), nb = read(fb, bb, sizeof bb);
    close(fa);
    close(fb);
    return na >= 0 && na == nb && !memcmp(ba, bb, (size_t)na);
}

static int same_inode(const char *a, const char *b) {
    struct stat sa, sb;
    if (stat(a, &sa) != 0 || stat(b, &sb) != 0) return -1;
    return sa.st_ino == sb.st_ino && sa.st_dev == sb.st_dev;
}

/* ------------------------------------------------------------------ */
/* Fixture 1: a live thread that names itself and answers the parent.  */
/* ------------------------------------------------------------------ */

static int report_fd;

static void *thread_body(void *arg) {
    (void)arg;
    prctl(PR_SET_NAME, "wdthread", 0, 0, 0);
    char line[256];
    snprintf(line, sizeof line, "tid %ld\n", (long)syscall(SYS_gettid));
    if (write(report_fd, line, strlen(line)) < 0) return NULL;
    char target[4096];
    ssize_t got = readlink("/proc/thread-self", target, sizeof target - 1);
    target[got < 0 ? 0 : got] = 0;
    snprintf(line, sizeof line, "thread-self %s\n", got < 0 ? "(err)" : target);
    if (write(report_fd, line, strlen(line)) < 0) return NULL;
    snprintf(line, sizeof line, "thread-self-stat-f1 %ld\n",
             field_of("/proc/thread-self/stat", 1));
    if (write(report_fd, line, strlen(line)) < 0) return NULL;
    char vp[512], vt[512];
    status_line("/proc/thread-self/status", "Pid", vp, sizeof vp);
    status_line("/proc/thread-self/status", "Tgid", vt, sizeof vt);
    snprintf(line, sizeof line, "thread-self-status %s / %s\n", vp, vt);
    if (write(report_fd, line, strlen(line)) < 0) return NULL;
    for (;;) pause();
    return NULL;
}

/* Fixture 2: a thread that reports its tid and then returns, so nobody joins
 * it and it stays a zombie thread of a live group. */
static void *zombie_thread(void *arg) {
    int fd = *(int *)arg;
    char line[32];
    snprintf(line, sizeof line, "%ld", (long)syscall(SYS_gettid));
    if (write(fd, line, strlen(line)) < 0) return NULL;
    return NULL;
}

/* Fixture 3: a thread that unshares its own filesystem context and its own
 * descriptor table - the case where "the task's own structure" and "the
 * group's" stop being the same answer, and the one that says whether a tid's
 * directory is built from the task or from its leader. */
static int split_fd;

static void *split_thread(void *arg) {
    (void)arg;
    unshare(CLONE_FS);
    if (chdir("/tmp") != 0) { /* reported only through the readings below */ }
    unshare(CLONE_FILES);
    int fd = open("/etc/hostname", O_RDONLY);
    char line[64];
    snprintf(line, sizeof line, "%ld %d\n", (long)syscall(SYS_gettid), fd);
    if (write(split_fd, line, strlen(line)) < 0) return NULL;
    for (;;) pause();
    return NULL;
}

int main(void) {
    int pipefd[2];
    if (pipe(pipefd) != 0) { perror("pipe"); return 1; }
    pid_t child = fork();
    if (child == 0) {
        close(pipefd[0]);
        report_fd = pipefd[1];
        pthread_t th;
        if (pthread_create(&th, NULL, thread_body, NULL) != 0) _exit(2);
        for (;;) pause();
    }
    close(pipefd[1]);
    report_fd = -1;

    char line[512];
    FILE *report = fdopen(pipefd[0], "r");
    char self_target[4096] = "?", self_stat1[64] = "?", self_status[256] = "?";
    pid_t tid = -1;
    /* Four lines, counted rather than read to EOF: the child holds the write
     * end open for as long as it lives, so there is no EOF to wait for. */
    for (int i = 0; i < 4 && fgets(line, sizeof line, report); i++) {
        printf("  [thread reports] %s", line);
        if (!strncmp(line, "tid ", 4)) tid = (pid_t)strtol(line + 4, NULL, 10);
        else if (!strncmp(line, "thread-self ", 12))
            snprintf(self_target, sizeof self_target, "%s", line + 12);
        else if (!strncmp(line, "thread-self-stat-f1 ", 20))
            snprintf(self_stat1, sizeof self_stat1, "%s", line + 20);
        else if (!strncmp(line, "thread-self-status ", 19))
            snprintf(self_status, sizeof self_status, "%s", line + 19);
    }

    pid_t pid = child;
    char tdir[64], pdir[64], ttdir[64];
    snprintf(tdir, sizeof tdir, "/proc/%d", (int)tid);
    snprintf(pdir, sizeof pdir, "/proc/%d", (int)pid);
    snprintf(ttdir, sizeof ttdir, "/proc/%d/task/%d", (int)pid, (int)tid);

    printf("\n== the fixture: leader %d, thread %d =========================\n",
           (int)pid, (int)tid);

    printf("\n-- is it a directory, and is it the same one as task/<tid>? --\n");
    show_ident("lstat /proc/<tid>", tdir, 0);
    show_ident("lstat /proc/<pid>", pdir, 0);
    show_ident("lstat /proc/<pid>/task/<tid>", ttdir, 0);
    printf("  /proc/<tid> is the same inode as task/<tid>?   %s\n",
           same_inode(tdir, ttdir) == 1 ? "yes" : "no");
    printf("  /proc/<tid> is the same inode as /proc/<pid>?  %s\n",
           same_inode(tdir, pdir) == 1 ? "yes" : "no");

    printf("\n-- the whole name set of each spelling ----------------------\n");
    /* Three lists, kept. `keep()` copies the pointers, so a later listing
     * cannot overwrite the one before it. */
    {
        char *sets[3][1024];
        int counts[3];
        const char *labels[3] = {"/proc/<pid>", "/proc/<tid>",
                                 "/proc/<pid>/task/<tid>"};
        const char *paths[3] = {pdir, tdir, ttdir};
        for (int s = 0; s < 3; s++) {
            int r = list_dir(paths[s]);
            if (r < 0) {
                printf("  %s: opendir -> %s\n", labels[s], strerror(-r));
                counts[s] = 0;
                continue;
            }
            counts[s] = nnames;
            for (int i = 0; i < nnames; i++) sets[s][i] = names[i];
            printf("\n  %s (%d entries):\n   ", labels[s], counts[s]);
            for (int i = 0; i < counts[s]; i++) printf(" %s", sets[s][i]);
            printf("\n");
        }
        for (int s = 1; s < 3; s++) {
            printf("\n  %s against %s:\n", labels[s], labels[0]);
            int any = 0;
            for (int i = 0; i < counts[s]; i++) {
                int found = 0;
                for (int j = 0; j < counts[0]; j++)
                    if (!strcmp(sets[s][i], sets[0][j])) found = 1;
                if (!found) { printf("    only in %s:  %s\n", labels[s], sets[s][i]); any = 1; }
            }
            for (int j = 0; j < counts[0]; j++) {
                int found = 0;
                for (int i = 0; i < counts[s]; i++)
                    if (!strcmp(sets[0][j], sets[s][i])) found = 1;
                if (!found) { printf("    only in %s: %s\n", labels[0], sets[0][j]); any = 1; }
            }
            if (!any) printf("    identical\n");
        }
    }

    printf("\n-- does readdir /proc list the tid? -------------------------\n");
    {
        list_dir("/proc");
        char want[16];
        snprintf(want, sizeof want, "%d", (int)tid);
        int found = 0, leader = 0;
        snprintf(want, sizeof want, "%d", (int)tid);
        for (int i = 0; i < nnames; i++)
            if (!strcmp(names[i], want)) found = 1;
        snprintf(want, sizeof want, "%d", (int)pid);
        for (int i = 0; i < nnames; i++)
            if (!strcmp(names[i], want)) leader = 1;
        printf("  /proc holds %d entries; leader %d %s, thread %d %s\n", nnames,
               (int)pid, leader ? "listed" : "ABSENT", (int)tid,
               found ? "LISTED" : "absent");
    }

    printf("\n-- stat: the task-shaped fields -----------------------------\n");
    {
        const char *labels[] = {"/proc/<pid>/stat", "/proc/<tid>/stat",
                                "/proc/<pid>/task/<tid>/stat"};
        const char *paths[] = {pdir, tdir, ttdir};
        for (int i = 0; i < 3; i++) {
            char p[128];
            snprintf(p, sizeof p, "%s/stat", paths[i]);
            printf("  %-28s f1 pid %-7ld f3 state %c f4 ppid %-7ld f5 pgid "
                   "%-7ld f6 sid %-7ld f19 threads %-3ld f38 exit_signal %ld\n",
                   labels[i], field_of(p, 1), field_char(p, 3), field_of(p, 4),
                   field_of(p, 5), field_of(p, 6), field_of(p, 19),
                   field_of(p, 38));
        }
    }

    printf("\n-- status: which id, and which chain ------------------------\n");
    {
        char p[128];
        snprintf(p, sizeof p, "%s/status", pdir);
        show_status("/proc/<pid>/status", p);
        snprintf(p, sizeof p, "%s/status", tdir);
        show_status("/proc/<tid>/status", p);
        snprintf(p, sizeof p, "%s/status", ttdir);
        show_status("/proc/<pid>/task/<tid>/status", p);
    }

    printf("\n-- comm: the name the thread set for itself ----------------\n");
    {
        char p[128];
        snprintf(p, sizeof p, "%s/comm", pdir);
        show_first("/proc/<pid>/comm", p, 40);
        snprintf(p, sizeof p, "%s/comm", tdir);
        show_first("/proc/<tid>/comm", p, 40);
        snprintf(p, sizeof p, "%s/stat", tdir);
        char *b = slurp(p, NULL);
        if (b) {
            char *a = strchr(b, '('), *z = strrchr(b, ')');
            if (a && z) { *z = 0; printf("  /proc/<tid>/stat field 2 (in parens) = %s\n", a + 1); }
        }
    }

    printf("\n-- the group-shaped files reached through the tid -----------\n");
    {
        char a[128], b[128];

        snprintf(a, sizeof a, "%s/maps", pdir);
        snprintf(b, sizeof b, "%s/maps", tdir);
        line_count("/proc/<pid>/maps", a);
        line_count("/proc/<tid>/maps", b);
        printf("  maps: %s\n",
               same_inode(a, b) == 1 ? "one inode for both spellings"
                                     : "DIFFERENT inodes");

        snprintf(b, sizeof b, "%s/fd", tdir);
        print_names("/proc/<tid>/fd", b);
        snprintf(a, sizeof a, "%s/fd", pdir);
        printf("  fd: %s\n",
               same_inode(a, b) == 1 ? "one inode for both spellings"
                                     : "DIFFERENT inodes");

        snprintf(b, sizeof b, "%s/ns/pid", tdir);
        show_link("/proc/<tid>/ns/pid", b);
        snprintf(a, sizeof a, "%s/ns/pid", pdir);
        show_link("/proc/<pid>/ns/pid", a);

        snprintf(b, sizeof b, "%s/exe", tdir);
        show_link("/proc/<tid>/exe", b);
        snprintf(b, sizeof b, "%s/cwd", tdir);
        show_link("/proc/<tid>/cwd", b);
        snprintf(b, sizeof b, "%s/cmdline", tdir);
        show_first("/proc/<tid>/cmdline", b, 60);
        snprintf(b, sizeof b, "%s/environ", tdir);
        printf("  /proc/<tid>/environ readable? %s\n",
               slurp(b, NULL) ? "yes" : strerror(errno));
        snprintf(b, sizeof b, "%s/task", tdir);
        print_names("/proc/<tid>/task", b);
        snprintf(b, sizeof b, "%s/statm", tdir);
        show_first("/proc/<tid>/statm", b, 60);
        snprintf(b, sizeof b, "%s/children", tdir);
        show_first("/proc/<tid>/children", b, 60);
        snprintf(b, sizeof b, "%s/limits", tdir);
        printf("  /proc/<tid>/limits readable? %s\n",
               slurp(b, NULL) ? "yes" : strerror(errno));
        snprintf(b, sizeof b, "%s/oom_score_adj", tdir);
        show_first("/proc/<tid>/oom_score_adj", b, 40);
        snprintf(b, sizeof b, "%s/uid_map", tdir);
        show_first("/proc/<tid>/uid_map", b, 40);
        snprintf(b, sizeof b, "%s/mountinfo", tdir);
        printf("  /proc/<tid>/mountinfo lines: %s\n",
               slurp(b, NULL) ? "(readable)" : strerror(errno));
    }

    printf("\n-- /proc/thread-self ---------------------------------------\n");
    printf("  target read inside the thread           = %s\n", self_target);
    printf("  its /stat field 1                       = %s", self_stat1);
    printf("  its /status Pid / Tgid                  = %s", self_status);
    printf("  is it the tid's directory?              %s\n",
           same_inode("/proc/thread-self", tdir) == 1 ? "yes" : "no");

    kill(child, SIGKILL);
    waitpid(child, NULL, 0);

    printf("\n== the zombie shape: a thread that exited, its leader alive ==\n");
    {
        int p2[2];
        if (pipe(p2) != 0) { perror("pipe"); return 1; }
        pid_t c2 = fork();
        if (c2 == 0) {
            close(p2[0]);
            /* A joinable thread that returns at once: nobody joins it, so it
             * stays a zombie thread of a live group. */
            static int fd;
            pthread_t th;
            fd = p2[1];
            if (pthread_create(&th, NULL, zombie_thread, &fd) != 0) _exit(2);
            for (;;) pause();
        }
        close(p2[1]);
        char zt[32] = {0};
        ssize_t got = read(p2[0], zt, sizeof zt - 1);
        close(p2[0]);
        /* The thread has written its tid and returned; give the exit time to
         * finish, because a race here reads as "the tid was never there". */
        usleep(300000);
        printf("  the thread reported tid %s\n",
               got > 0 ? zt : "(nothing at all)");
        if (got > 0) {
            char ztdir[64], zpdir[64];
            snprintf(ztdir, sizeof ztdir, "/proc/%s", zt);
            snprintf(zpdir, sizeof zpdir, "/proc/%d", (int)c2);
            show_ident("lstat /proc/<zombie tid>", ztdir, 0);
            char p[128];
            snprintf(p, sizeof p, "%s/stat", ztdir);
            printf("  /proc/<zombie tid>/stat     f1 pid %-7ld f3 state %c f38 %ld\n",
                   field_of(p, 1), field_char(p, 3), field_of(p, 38));
            snprintf(p, sizeof p, "%s/stat", zpdir);
            printf("  /proc/<leader>/stat         f1 pid %-7ld f3 state %c f38 %ld\n",
                   field_of(p, 1), field_char(p, 3), field_of(p, 38));
            snprintf(p, sizeof p, "%s/status", ztdir);
            show_status("/proc/<zombie tid>/status", p);
            snprintf(p, sizeof p, "%s/task", zpdir);
            print_names("/proc/<leader>/task (is the dead tid listed?)", p);
        } else {
            printf("  (the zombie-thread fixture did not report a tid)\n");
        }
        kill(c2, SIGKILL);
        waitpid(c2, NULL, 0);
    }

    printf("\n== a thread that unshared its own fs and its own files ======\n");
    {
        int p3[2];
        if (pipe(p3) != 0) { perror("pipe"); return 1; }
        pid_t c3 = fork();
        if (c3 == 0) {
            close(p3[0]);
            split_fd = p3[1];
            pthread_t th;
            if (pthread_create(&th, NULL, split_thread, NULL) != 0) _exit(2);
            for (;;) pause();
        }
        close(p3[1]);
        char st[64] = {0};
        ssize_t got = read(p3[0], st, sizeof st - 1);
        close(p3[0]);
        usleep(200000);
        if (got > 0) {
            long stid = -1;
            int sfd = -1;
            sscanf(st, "%ld %d", &stid, &sfd);
            printf("  leader %d, thread %ld (its own new fd %d)\n", (int)c3,
                   stid, sfd);
            char a[160], b[160], c[200];
            snprintf(a, sizeof a, "/proc/%d/cwd", (int)c3);
            snprintf(b, sizeof b, "/proc/%ld/cwd", stid);
            snprintf(c, sizeof c, "/proc/%d/task/%ld/cwd", (int)c3, stid);
            show_link("/proc/<leader>/cwd", a);
            show_link("/proc/<tid>/cwd", b);
            show_link("/proc/<pid>/task/<tid>/cwd", c);
            snprintf(a, sizeof a, "/proc/%d/fd", (int)c3);
            snprintf(b, sizeof b, "/proc/%ld/fd", stid);
            print_names("/proc/<leader>/fd", a);
            print_names("/proc/<tid>/fd", b);
            snprintf(b, sizeof b, "/proc/%ld/stat", stid);
            snprintf(c, sizeof c, "/proc/%d/task/%ld/stat", (int)c3, stid);
            printf("  /proc/<tid>/stat vs /proc/<pid>/task/<tid>/stat: %s\n",
                   same_file(b, c) ? "byte for byte" : "DIFFERENT");
            snprintf(a, sizeof a, "/proc/%d/stat", (int)c3);
            printf("  and against the leader's own record: %s\n",
                   same_file(a, b) ? "the SAME (wrong - the two tasks differ)"
                                   : "different, as two tasks should be");
            snprintf(b, sizeof b, "/proc/%ld/comm", stid);
            show_first("/proc/<tid>/comm", b, 40);
        } else {
            printf("  (the split-thread fixture did not report)\n");
        }
        kill(c3, SIGKILL);
        waitpid(c3, NULL, 0);
    }

    printf("\n== done ====================================================\n");
    return 0;
}
