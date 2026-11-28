/*
 * What does Linux's TIOCNOTTY do, exactly, and to whom?
 *
 * Every scenario is forked into its own session so the answer to "who is the
 * terminal's session" cannot leak from one to the next. Printed, not asserted:
 * the numbers are the point.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

static volatile sig_atomic_t hup_l, cont_l, hup_b, cont_b;

static volatile sig_atomic_t seq[4], seqn;
static void note(int sig) {
    int at = seqn;
    if (at < 4) { seq[at] = sig; seqn = at + 1; }
}
static void on_hup(int s) { (void)s; hup_l++; hup_b++; note(s); }
static void on_cont(int s) { (void)s; cont_l++; cont_b++; note(s); }

static char slave_path[128];
static int master = -1;

static void pair(void) {
    master = posix_openpt(O_RDWR | O_NOCTTY);
    if (master < 0) { perror("posix_openpt"); exit(1); }
    grantpt(master);
    unlockpt(master);
    snprintf(slave_path, sizeof slave_path, "%s", ptsname(master));
}

/* Field 7 of /proc/<pid>/stat: the controlling terminal's device number, 0 for
 * none. The comm field can hold spaces and ')', so parse from the last ')'. */
static long tty_nr(pid_t pid) {
    char path[64], buf[4096];
    snprintf(path, sizeof path, "/proc/%d/stat", pid);
    int fd = open(path, O_RDONLY);
    if (fd < 0) return -1;
    /* `/proc` can answer a short read (measured here: the first call came back
     * after thirteen bytes), so this loops rather than trusting one count. */
    size_t n = 0;
    while (n < sizeof buf - 1) {
        ssize_t got = read(fd, buf + n, sizeof buf - 1 - n);
        if (got <= 0) break;
        n += (size_t)got;
        if (buf[n - 1] == '\n') break;
    }
    close(fd);
    if (n == 0) { printf("[tty_nr: read returned nothing]\n"); return -1; }
    buf[n] = 0;
    char *p = strrchr(buf, ')');
    if (!p) return -1;
    p++;
    int field = 3; /* after comm the tokens start at field 3 */
    char *tok = strtok(p, " ");
    while (tok && field < 7) { tok = strtok(NULL, " "); field++; }
    return tok ? atol(tok) : -1;
}

static void say(const char *tag, const char *what, long v, long e) {
    printf("%-3s %-34s %6ld errno=%-2ld\n", tag, what, v, e);
}

/* TIOCSPGRP takes a pointer; keep it in one place so no scenario gets it wrong. */
static int set_fg(int fd, pid_t pg) { return ioctl(fd, TIOCSPGRP, &pg); }

static void handlers(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_hup;
    sigaction(SIGHUP, &sa, NULL);
    sa.sa_handler = on_cont;
    sigaction(SIGCONT, &sa, NULL);
}

/* S1: the session leader that holds the tty hands it back, with a child in a
 * different group wearing the foreground - so the signal's *recipient* is a
 * claim about the foreground group and not about the caller. */
static void s1(void) {
    setsid();
    int s = open(slave_path, O_RDWR);
    say("S1", "leader open slave", s, errno);
    say("S1", "ctty before (tty_nr)", tty_nr(getpid()), 0);
    handlers();

    int rep[2];
    if (pipe(rep) < 0) exit(1);
    pid_t b = fork();
    if (b == 0) {
        close(rep[0]);
        setpgid(0, 0);
        handlers();
        pid_t mine = getpgrp();
        if (write(rep[1], &mine, sizeof mine) != sizeof mine) _exit(1);
        for (int i = 0; i < 200 && !hup_b; i++) usleep(5000);
        int h = hup_b, c = cont_b;
        if (write(rep[1], &h, sizeof h) != sizeof h) _exit(1);
        if (write(rep[1], &c, sizeof c) != sizeof c) _exit(1);
        /* Is the pair still a terminal for the group that wore it? */
        errno = 0;
        int d = open("/dev/tty", O_RDWR);
        int de = errno;
        if (d >= 0) close(d);
        fcntl(s, F_SETFL, O_NONBLOCK);
        int r;
        errno = 0;
        char byte;
        r = read(s, &byte, 1);
        int re = errno;
        int w[3] = { d, de, r };
        if (write(rep[1], w, sizeof w) != sizeof w) _exit(1);
        if (write(rep[1], &re, sizeof re) != sizeof re) _exit(1);
        _exit(0);
    }
    close(rep[1]);
    setpgid(b, b);
    pid_t bpg = 0;
    if (read(rep[0], &bpg, sizeof bpg) != sizeof bpg) exit(1);

    errno = 0;
    int rc = set_fg(s, bpg);
    say("S1", "TIOCSPGRP to the child's group", rc, errno);
    errno = 0;
    int g = tcgetpgrp(s);
    printf("S1  tcgetpgrp before                %6d child=%d errno=%ld\n", g, (int)bpg, errno);

    errno = 0;
    rc = ioctl(s, TIOCNOTTY);
    say("S1", "TIOCNOTTY", rc, errno);
    printf("S1  the caller's own signals        hup=%d cont=%d\n", (int)hup_l, (int)cont_l);

    errno = 0;
    g = tcgetpgrp(s);
    say("S1", "tcgetpgrp after", g, errno);
    say("S1", "ctty after (tty_nr)", tty_nr(getpid()), 0);
    errno = 0;
    int d = open("/dev/tty", O_RDWR);
    say("S1", "open /dev/tty after", d, errno);
    if (d >= 0) close(d);

    errno = 0;
    rc = ioctl(s, TIOCNOTTY);
    say("S1", "TIOCNOTTY a second time", rc, errno);

    int g2 = -1;
    errno = 0;
    rc = ioctl(s, TIOCGPGRP, &g2);
    printf("S1  TIOCGPGRP on the slave after    %6d errno=%ld val=%d\n", rc, errno, g2);

    fcntl(s, F_SETFL, O_NONBLOCK);
    char byte;
    errno = 0;
    rc = read(s, &byte, 1);
    say("S1", "read the slave after", rc, errno);
    errno = 0;
    rc = write(s, "x", 1);
    say("S1", "write the slave after", rc, errno);

    int bh = -1, bc = -1;
    int w[3], re = -1;
    if (read(rep[0], &bh, sizeof bh) != sizeof bh) exit(1);
    if (read(rep[0], &bc, sizeof bc) != sizeof bc) exit(1);
    if (read(rep[0], w, sizeof w) != sizeof w) exit(1);
    if (read(rep[0], &re, sizeof re) != sizeof re) exit(1);
    printf("S1  the foreground child's signals  hup=%d cont=%d\n", bh, bc);
    printf("S1  and its /dev/tty after          %6d errno=%d\n", w[0], w[1]);
    printf("S1  and its read of the slave       %6d errno=%d\n", w[2], re);
    int st = 0;
    waitpid(b, &st, 0);
    _exit(0);
}

/* S3: a plain process, no controlling terminal, asks to give one back. */
static void s3(void) {
    int s = open(slave_path, O_RDWR | O_NOCTTY);
    say("S3", "no-ctty open of the slave", s, errno);
    say("S3", "its tty_nr", tty_nr(getpid()), 0);
    errno = 0;
    int rc = ioctl(s, TIOCNOTTY);
    say("S3", "TIOCNOTTY with no ctty", rc, errno);
    _exit(0);
}

/* S4: a session leader that never claimed anything. */
static void s4(void) {
    setsid();
    int s = open(slave_path, O_RDWR | O_NOCTTY);
    say("S4", "session leader, O_NOCTTY open", s, errno);
    errno = 0;
    int rc = ioctl(s, TIOCNOTTY);
    say("S4", "TIOCNOTTY without claiming", rc, errno);
    _exit(0);
}

/* S5: the master end of the pair the caller holds by its slave. */
static void s5(void) {
    setsid();
    int s = open(slave_path, O_RDWR);
    errno = 0;
    int rc = ioctl(s, TIOCSCTTY, 0);
    say("S5", "TIOCSCTTY", rc, errno);
    int m2 = open(ptsname(master), O_RDWR); /* fresh slave fd is not the point */
    (void)m2;
    errno = 0;
    rc = ioctl(master, TIOCNOTTY);
    say("S5", "TIOCNOTTY on the master", rc, errno);
    say("S5", "its ctty after", tty_nr(getpid()), 0);
    _exit(0);
}

/* S2: a child of the session, holding the tty, but not the leader. */
static void s2(void) {
    setsid();
    int s = open(slave_path, O_RDWR);
    errno = 0;
    int rc = ioctl(s, TIOCSCTTY, 0);
    say("S2", "TIOCSCTTY (leader)", rc, errno);
    errno = 0;
    int d = open("/dev/tty", O_RDWR);
    say("S2", "leader /dev/tty", d, errno);
    if (d >= 0) close(d);

    pid_t c = fork();
    if (c == 0) {
        say("S2", "child tty_nr before", tty_nr(getpid()), 0);
        errno = 0;
        rc = ioctl(s, TIOCNOTTY);
        say("S2", "child TIOCNOTTY", rc, errno);
        say("S2", "child tty_nr after", tty_nr(getpid()), 0);
        errno = 0;
        d = open("/dev/tty", O_RDWR);
        say("S2", "child /dev/tty after", d, errno);
        if (d >= 0) close(d);
        int g = -1;
        errno = 0;
        rc = ioctl(s, TIOCGPGRP, &g);
        printf("S2  child TIOCGPGRP                 %6d errno=%ld val=%d\n", rc, errno, g);
        _exit(0);
    }
    int st;
    waitpid(c, &st, 0);
    say("S2", "leader tty_nr after child", tty_nr(getpid()), 0);
    errno = 0;
    int g2 = -1;
    rc = ioctl(s, TIOCGPGRP, &g2);
    printf("S2  leader TIOCGPGRP               %6d errno=%ld val=%d\n", rc, errno, g2);
    _exit(0);
}

/* S6: the leader's own group is already the foreground (TIOCSCTTY put it
 * there), so nothing it hears after the call can be a tcsetpgrp's SIGCONT. */
static void s6(void) {
    setsid();
    int s = open(slave_path, O_RDWR);
    errno = 0;
    int rc = ioctl(s, TIOCSCTTY, 0);
    say("S6", "TIOCSCTTY", rc, errno);
    handlers();
    for (int i = 0; i < 50 && hup_l == 0; i++) usleep(1000); /* settle */
    seqn = 0;
    errno = 0;
    rc = ioctl(s, TIOCNOTTY);
    say("S6", "TIOCNOTTY in the foreground", rc, errno);
    for (int i = 0; i < 60 && (hup_l + cont_l) < 2; i++) usleep(5000);
    printf("S6  its own signals                 hup=%d cont=%d n=%d seq=%d,%d\n", (int)hup_l, (int)cont_l, (int)seqn, (int)seq[0], (int)seq[1]);
    _exit(0);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    pair();
    static void (*scenarios[])(void) = { s1, s2, s3, s4, s5, s6 };
    for (unsigned i = 0; i < sizeof scenarios / sizeof scenarios[0]; i++) {
        fflush(stdout);
        pid_t p = fork();
        if (p == 0) {
            scenarios[i]();
        }
        int st = 0;
        waitpid(p, &st, 0);
        if (WIFSIGNALED(st)) printf("!!  scenario %u died of signal %d\n", i + 1, WTERMSIG(st));
    }
    return 0;
}
