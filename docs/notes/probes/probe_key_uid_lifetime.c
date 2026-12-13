// probe_key_uid_lifetime.c - Linux's key lifetime, measured on a spare uid.
//
// Run as root (`setuid` and `/proc/key-users` are needed). The spare uid must
// not have been used by an earlier run: it starts with no keys charged.
//
// A. As the spare uid, create the process keyring and fill it to the 200-key
//    ceiling. Then unlink every key the process holds, and add+unlink 5000 more.
//    If unlink drops the last reference (Linux's key GC), the loop runs past the
//    ceiling; if the keys stay charged, the first add after the drain is EDQUOT.
// B. The same uid creates its user keyring and one key, prints what it sees,
//    and exits. The parent reads `/proc/key-users` before and after: the
//    question is whether the uid's key rows die with its last process.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define KEY_SPEC_PROCESS_KEYRING -2
#define KEY_SPEC_USER_KEYRING -4
#define KEYCTL_GET_KEYRING_ID 0
#define KEYCTL_UNLINK 9

static long keyctl(int op, unsigned long a2, unsigned long a3, unsigned long a4,
                   unsigned long a5) {
    return syscall(SYS_keyctl, op, a2, a3, a4, a5);
}

static long add_key(const char *type, const char *desc, const void *payload,
                    size_t plen, int ring) {
    return syscall(SYS_add_key, type, desc, payload, plen, ring);
}

static int key_user_row(unsigned long uid, char *line, size_t len) {
    FILE *f = fopen("/proc/key-users", "r");
    if (!f) {
        return -1;
    }
    int found = 0;
    *line = 0;
    char *row = NULL;
    size_t cap = 0;
    while (getline(&row, &cap, f) > 0) {
        unsigned long row_uid;
        if (sscanf(row, "%lu", &row_uid) == 1 && row_uid == uid) {
            snprintf(line, len, "%s", row);
            found = 1;
            break;
        }
    }
    free(row);
    fclose(f);
    return found;
}

// Unlink every key the process holds except its process keyring `keep`.
static long drain(int keep, int out_fd) {
    FILE *listing = fopen("/proc/self/keys", "r");
    if (!listing) {
        dprintf(out_fd, "self/keys: %s\n", strerror(errno));
        return -1;
    }
    char *row = NULL;
    size_t cap = 0;
    long lines = 0, drained = 0;
    while (getline(&row, &cap, listing) > 0) {
        unsigned long id;
        lines++;
        if (sscanf(row, "%lx", &id) != 1) {
            continue;
        }
        if (id == (unsigned long)keep) {
            continue;
        }
        if (keyctl(KEYCTL_UNLINK, id, KEY_SPEC_PROCESS_KEYRING, 0, 0) == 0) {
            drained++;
        }
    }
    free(row);
    fclose(listing);
    dprintf(out_fd, "self/keys listed %ld, drained %ld\n", lines, drained);
    return drained;
}

static void child_probe(int out_fd, int ack_fd, unsigned long spare) {
    if (setgid(spare) != 0 || setuid(spare) != 0) {
        dprintf(out_fd, "setuid: %s\n", strerror(errno));
        _exit(5);
    }
    long ring = keyctl(KEYCTL_GET_KEYRING_ID, KEY_SPEC_PROCESS_KEYRING, 1, 0, 0);
    dprintf(out_fd, "process ring=%ld\n", ring);
    long filled = 0;
    int fill_errno = 0;
    for (long i = 0; i < 5000; i++) {
        char desc[32];
        snprintf(desc, sizeof desc, "fill-%ld", i);
        long serial = add_key("user", desc, "x", 1, KEY_SPEC_PROCESS_KEYRING);
        if (serial < 0) {
            fill_errno = errno;
            break;
        }
        filled++;
    }
    dprintf(out_fd, "fill=%ld fill_errno=%d\n", filled, fill_errno);
    long drained = drain((int)ring, out_fd);
    long looped = 0;
    int loop_errno = 0;
    long stopped = -1;
    for (long i = 0; i < 5000; i++) {
        char desc[32];
        snprintf(desc, sizeof desc, "loop-%ld", i);
        long serial = add_key("user", desc, "x", 1, KEY_SPEC_PROCESS_KEYRING);
        if (serial < 0) {
            stopped = i;
            loop_errno = errno;
            break;
        }
        if (keyctl(KEYCTL_UNLINK, serial, KEY_SPEC_PROCESS_KEYRING, 0, 0) != 0) {
            dprintf(out_fd, "unlink %ld: %s\n", serial, strerror(errno));
            _exit(7);
        }
        looped++;
    }
    dprintf(out_fd, "drained=%ld loop=%ld stopped=%ld loop_errno=%d\n", drained,
            looped, stopped, loop_errno);
    long user_ring = keyctl(KEYCTL_GET_KEYRING_ID, KEY_SPEC_USER_KEYRING, 1, 0, 0);
    long user_key = user_ring < 0
                        ? -1
                        : add_key("user", "spare-key", "y", 1, KEY_SPEC_USER_KEYRING);
    dprintf(out_fd, "user_ring=%ld user_key=%ld\n", user_ring, user_key);
    read(ack_fd, &(char){0}, 1);
}

int main(void) {
    const unsigned long spare = 54322;
    char row[512];
    int start = key_user_row(spare, row, sizeof row);
    printf("start: /proc/key-users row=%d %s", start, row);
    int pipefd[2], ack[2];
    if (pipe(pipefd) != 0 || pipe(ack) != 0) {
        return 2;
    }
    pid_t child = fork();
    if (child == 0) {
        close(pipefd[0]);
        close(ack[1]);
        child_probe(pipefd[1], ack[0], spare);
        _exit(0);
    }
    close(pipefd[1]);
    close(ack[0]);
    FILE *out = fdopen(pipefd[0], "r");
    if (!out) {
        return 3;
    }
    char report[512];
    for (int lines = 0; lines < 5 && fgets(report, sizeof report, out); lines++) {
        printf("%s", report);
    }
    fclose(out);
    int before = key_user_row(spare, row, sizeof row);
    printf("alive: /proc/key-users row=%d %s", before, row);
    if (write(ack[1], "x", 1) != 1) {
        return 4;
    }
    waitpid(child, NULL, 0);
    usleep(1000000);
    int after = key_user_row(spare, row, sizeof row);
    printf("after: /proc/key-users row=%d %s", after, row);
    return 0;
}
