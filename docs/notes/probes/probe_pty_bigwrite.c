#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>
int main(void) {
    int m = posix_openpt(O_RDWR | O_NOCTTY);
    if (m < 0) { perror("posix_openpt"); return 1; }
    if (grantpt(m) || unlockpt(m)) { perror("grant/unlock"); return 1; }
    char *name = ptsname(m);
    int s = open(name, O_RDWR | O_NOCTTY);
    if (s < 0) { perror("open slave"); return 1; }
    struct termios t;
    if (tcgetattr(s, &t)) { perror("tcgetattr"); return 1; }
    cfmakeraw(&t);
    if (tcsetattr(s, TCSANOW, &t)) { perror("tcsetattr"); return 1; }
    pid_t pid = fork();
    if (pid == 0) {
        char buf[256];
        size_t total = 0;
        usleep(100000);
        while (total < 100000) {
            ssize_t n = read(s, buf, sizeof buf);
            if (n <= 0) break;
            total += (size_t)n;
            usleep(2000);
        }
        _exit(total == 100000 ? 0 : 2);
    }
    alarm(8);
    static char buf[100000];
    memset(buf, 'a', sizeof buf);
    ssize_t n = write(m, buf, sizeof buf);
    int e = errno;
    printf("master write: n=%zd errno=%d\n", n, e);
    fflush(stdout);
    int st = 0;
    waitpid(pid, &st, 0);
    printf("child status=%d total_ok=%d\n", st, WIFEXITED(st) && WEXITSTATUS(st) == 0);
    return 0;
}
