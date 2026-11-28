/* Probe host Linux's klogctl (= syslog(2)) answers for t-syslog's claims. */
#include <stdio.h>
#include <errno.h>
#include <string.h>
#include <unistd.h>
#include <sys/klog.h>

static long syscall_wrapper(int type, char *buf, int len) {
    return klogctl(type, buf, len);
}

static long kl(int type, char *buf, int len) {
    long r = syscall_wrapper(type, buf, len);
    printf("type %2d len %4d -> %ld (errno=%d %s)\n", type, len, r,
           r < 0 ? errno : 0, r < 0 ? strerror(errno) : "");
    return r;
}

/* klogctl is glibc's wrapper. */
int main(void) {
    printf("uid=%d euid=%d\n", getuid(), geteuid());
    long unread = kl(9, 0, 0);
    long cap = kl(10, 0, 0);
    static char buf[512];
    long got = kl(3, buf, 512);
    long again = kl(3, buf, 512);
    printf("READ_ALL twice equal: %s (%ld vs %ld)\n",
           got == again ? "yes" : "no", got, again);
    printf("unread after READ_ALL: %ld (before %ld)\n", kl(9, 0, 0), unread);
    kl(3, 0, 512);              /* null buffer -> expect EINVAL */
    kl(2, 0, 512);              /* null buffer -> expect EINVAL */
    kl(8, 0, 0);                /* level 0 -> expect EINVAL */
    kl(8, 0, 9);                /* level 9 -> expect EINVAL */
    kl(8, 0, 5);                /* level 5 -> expect 0 */
    kl(0, 0, 0);                /* CLOSE -> 0 */
    kl(1, 0, 0);                /* OPEN -> 0 */
    kl(6, 0, 0);                /* CONSOLE_OFF -> 0 */
    kl(7, 0, 0);                /* CONSOLE_ON -> 0 */
    long c = kl(5, 0, 0);       /* CLEAR -> 0 */
    long tail = kl(3, buf, 512);
    printf("tail after CLEAR: %ld\n", tail);
    kl(99, 0, 0);               /* unknown -> EINVAL */
    (void)cap; (void)c;
    return 0;
}
