/* What a pty's foreground process group *is*, on a current host.
 *
 * The question: is the foreground group session state (Linux's answer - only a
 * session that holds the terminal has one, and only that session may move it),
 * or is it "whoever reads" (the shape this kernel has)?
 *
 * Each scenario runs in its own forked child, so setsid/TIOCSCTTY and a refused
 * call's leftovers cannot leak from one row into the next.
 *
 *   cc -O0 -o probe_tty_fg probe_tty_fg.c && ./probe_tty_fg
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

static int master = -1, slave = -1;

static void open_pair(void) {
    master = posix_openpt(O_RDWR | O_NOCTTY);
    if (master < 0) { perror("posix_openpt"); exit(1); }
    if (grantpt(master) || unlockpt(master)) { perror("grantpt/unlockpt"); exit(1); }
    const char *name = ptsname(master);
    slave = open(name, O_RDWR | O_NOCTTY);
    if (slave < 0) { perror("open slave"); exit(1); }
    printf("    pair %s master=%d slave=%d\n", name, master, slave);
}

static void where(void) {
    printf("    me: pid %d sid %d pgrp %d\n", getpid(), getsid(0), getpgrp());
}

static void gprg(const char *what, int fd) {
    int v = -12345;
    int rc = ioctl(fd, TIOCGPGRP, &v);
    printf("%-56s rc=%2d %-8s value=%d\n", what, rc,
           rc < 0 ? strerrorname_np(errno) : "", v);
}

static void sprgp(const char *what, int fd, pid_t pgid) {
    int arg = pgid;
    int rc = ioctl(fd, TIOCSPGRP, &arg);
    printf("%-56s rc=%2d %-8s (named %d)\n", what, rc,
           rc < 0 ? strerrorname_np(errno) : "", pgid);
}

static void raw(const char *what, int fd, unsigned long req, void *arg) {
    errno = 0;
    int rc = ioctl(fd, req, arg);
    printf("%-56s rc=%2d %-8s\n", what, rc, rc < 0 ? strerrorname_np(errno) : "");
}

static void scenario(const char *name, void (*body)(void)) {
    fflush(stdout);
    pid_t p = fork();
    if (p == 0) {
        printf("--- %s\n", name);
        body();
        fflush(stdout);
        _exit(0);
    }
    int st;
    waitpid(p, &st, 0);
}

/* A: a pair nobody holds. */
static void a_fresh_pair(void) {
    open_pair();
    gprg("A fresh: TIOCGPGRP(slave)", slave);
    gprg("A fresh: TIOCGPGRP(master)", master);
    sprgp("A fresh: TIOCSPGRP(slave, pgrp)", slave, getpgrp());
    sprgp("A fresh: TIOCSPGRP(master, pgrp)", master, getpgrp());
    raw("A fresh: TIOCSWINSZ(master)", master, TIOCSWINSZ, &(struct winsize){40, 120, 0, 0});
    raw("A fresh: TIOCNOTTY(slave)", slave, TIOCNOTTY, NULL);
}

/* B: a session leader that has not made the pair its controlling terminal. */
static void b_session_no_ctty(void) {
    setsid();
    open_pair();
    where();
    gprg("B no TIOCSCTTY: TIOCGPGRP(slave)", slave);
    sprgp("B no TIOCSCTTY: TIOCSPGRP(slave, self)", slave, getpgrp());
    gprg("B   after that attempt", slave);
}

/* C: the session leader that owns it, moving the group about. */
static void c_session_with_ctty(void) {
    setsid();
    open_pair();
    where();
    raw("C TIOCSCTTY(slave)", slave, TIOCSCTTY, NULL);
    gprg("C after TIOCSCTTY: TIOCGPGRP(slave)", slave);
    gprg("C after TIOCSCTTY: TIOCGPGRP(master)", master);

    pid_t kid = fork();
    if (kid == 0) { setpgid(0, 0); pause(); _exit(0); }
    setpgid(kid, kid);
    printf("    kid pid %d pgrp %d\n", kid, kid);
    sprgp("C TIOCSPGRP(slave, kid's group)", slave, kid);
    gprg("C   answer", slave);

    /* back to its own group */
    sprgp("C TIOCSPGRP(slave, self again)", slave, getpgrp());
    gprg("C   answer", slave);

    /* a group that names nothing */
    sprgp("C TIOCSPGRP(slave, 999999)", slave, 999999);
    sprgp("C TIOCSPGRP(slave, 0)", slave, 0);
    sprgp("C TIOCSPGRP(slave, -1)", slave, -1);

    /* the pointer question, now that the session holds it */
    errno = 0;
    int rc = ioctl(slave, TIOCGPGRP, NULL);
    printf("%-56s rc=%2d %-8s\n", "C TIOCGPGRP(slave, NULL)", rc, rc < 0 ? strerrorname_np(errno) : "");
    errno = 0;
    rc = ioctl(slave, TIOCSPGRP, NULL);
    printf("%-56s rc=%2d %-8s\n", "C TIOCSPGRP(slave, NULL)", rc, rc < 0 ? strerrorname_np(errno) : "");
    kill(kid, SIGKILL);
    waitpid(kid, 0, 0);
}

/* D: this process is outside the session that holds the pair. */
static void d_outsider(void) {
    open_pair();
    pid_t holder = fork();
    if (holder == 0) {
        setsid();
        ioctl(slave, TIOCSCTTY, 0);
        pause();
        _exit(0);
    }
    usleep(50000);
    where();
    printf("    holder pid %d owns it\n", holder);
    gprg("D outsider: TIOCGPGRP(slave)", slave);
    sprgp("D outsider: TIOCSPGRP(slave, self)", slave, getpgrp());
    sprgp("D outsider: TIOCSPGRP(slave, holder's group)", slave, holder);
    raw("D outsider: TIOCSWINSZ(master)", master, TIOCSWINSZ, &(struct winsize){24, 80, 0, 0});
    kill(holder, SIGKILL);
    waitpid(holder, 0, 0);
}

/* E: a group in a session that is not the terminal's. */
static void e_foreign_group(void) {
    setsid();
    open_pair();
    ioctl(slave, TIOCSCTTY, 0);
    pid_t other = fork();
    if (other == 0) { setsid(); pause(); _exit(0); }
    usleep(30000);
    gprg("E this session: TIOCGPGRP(slave)", slave);
    sprgp("E TIOCSPGRP(slave, a group in another session)", slave, other);
    gprg("E   answer", slave);
    kill(other, SIGKILL);
    waitpid(other, 0, 0);
}

/* F: a reader in a different session parks in read(); does the group move? */
static void f_foreign_reader(void) {
    setsid();
    open_pair();
    ioctl(slave, TIOCSCTTY, 0);
    pid_t reader = fork();
    if (reader == 0) {
        setsid();
        setpgid(0, 0);
        close(master);
        char b[8];
        ssize_t n = read(slave, b, sizeof b);   /* parks: nobody writes */
        (void)n;
        _exit(0);
    }
    usleep(120000);
    gprg("F foreign-session reader parked in read: TIOCGPGRP(slave)", slave);
    kill(reader, SIGKILL);
    waitpid(reader, 0, 0);
}

/* G: the same, but the reader is *in* the session and a group of its own. */
static void g_same_session_reader(void) {
    setsid();
    open_pair();
    ioctl(slave, TIOCSCTTY, 0);
    pid_t reader = fork();
    if (reader == 0) {
        setpgid(0, 0);
        char b[8];
        ssize_t n = read(slave, b, sizeof b);
        (void)n;
        _exit(0);
    }
    setpgid(reader, reader);
    usleep(120000);
    gprg("G same-session reader in its own group, parked: TIOCGPGRP(slave)", slave);
    kill(reader, SIGKILL);
    waitpid(reader, 0, 0);
}

/* H: the controlling terminal is dropped and re-asked. */
static void h_notty(void) {
    setsid();
    open_pair();
    ioctl(slave, TIOCSCTTY, 0);
    gprg("H before TIOCNOTTY: TIOCGPGRP(slave)", slave);
    raw("H TIOCNOTTY(slave)", slave, TIOCNOTTY, NULL);
    gprg("H after TIOCNOTTY: TIOCGPGRP(slave)", slave);
    raw("H after TIOCNOTTY: TIOCSCTTY(slave) again", slave, TIOCSCTTY, NULL);
    gprg("H and the group it came back with", slave);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("foreground group of a pty pair, measured\n");
    scenario("A pair nobody holds", a_fresh_pair);
    scenario("B session leader, pair not claimed", b_session_no_ctty);
    scenario("C session that owns it", c_session_with_ctty);
    scenario("D outsider", d_outsider);
    scenario("E a group in another session", e_foreign_group);
    scenario("F a foreign-session reader parked", f_foreign_reader);
    scenario("G a same-session reader parked", g_same_session_reader);
    scenario("H after TIOCNOTTY", h_notty);
    return 0;
}
