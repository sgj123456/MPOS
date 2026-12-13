// probe_cgroup_ns_identity.c - what a cgroup namespace's identity is on Linux.
//
// Run inside a user namespace (`unshare -UCr ./probe`), because creating a
// cgroup namespace wants CAP_SYS_ADMIN. The question is whether two separate
// `unshare(CLONE_NEWCGROUP)` calls from the *same* cgroup are one identity or
// two, and whether a `fork` shares it:
//
//   - if each unshare gets a fresh `ns_common.inum`, the number is minted per
//     namespace object (this kernel cached it by view-root path instead);
//   - the forked child must report the parent's second number.
//
// Every namespace is held by an open descriptor while the next is made, so an
// id that was freed cannot be reused and read as "the same number twice" -
// Linux's nsfs inode numbers are recycled once no descriptor (and no task)
// holds the namespace.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static unsigned long long held_ino(int fd) {
    struct stat st;
    if (fstat(fd, &st) != 0) {
        fprintf(stderr, "fstat: %s\n", strerror(errno));
        exit(2);
    }
    return (unsigned long long)st.st_ino;
}

static int hold_ns(void) {
    int fd = open("/proc/self/ns/cgroup", O_RDONLY);
    if (fd < 0) {
        fprintf(stderr, "open ns: %s\n", strerror(errno));
        exit(2);
    }
    return fd;
}

int main(void) {
    int inherited = hold_ns();
    unsigned long long inherited_ino = held_ino(inherited);
    printf("inherited %llu\n", inherited_ino);

    if (unshare(CLONE_NEWCGROUP) != 0) {
        fprintf(stderr, "unshare 1: %s\n", strerror(errno));
        return 3;
    }
    int first = hold_ns();
    unsigned long long first_ino = held_ino(first);
    printf("first %llu\n", first_ino);

    if (unshare(CLONE_NEWCGROUP) != 0) {
        fprintf(stderr, "unshare 2: %s\n", strerror(errno));
        return 3;
    }
    int second = hold_ns();
    unsigned long long second_ino = held_ino(second);
    printf("second %llu\n", second_ino);

    int pipefd[2];
    if (pipe(pipefd) != 0) {
        fprintf(stderr, "pipe: %s\n", strerror(errno));
        return 4;
    }
    fflush(stdout);
    pid_t child = fork();
    if (child == 0) {
        unsigned long long mine = held_ino(hold_ns());
        ssize_t n = write(pipefd[1], &mine, sizeof mine);
        _exit(n == (ssize_t)sizeof mine ? 0 : 5);
    }
    unsigned long long theirs = 0;
    if (read(pipefd[0], &theirs, sizeof theirs) != (ssize_t)sizeof theirs) {
        fprintf(stderr, "read: %s\n", strerror(errno));
        return 6;
    }
    waitpid(child, NULL, 0);
    printf("child %llu\n", theirs);
    printf("same-across-unshares %s\n", first_ino == second_ino ? "yes" : "no");
    printf("fork-shares %s\n", theirs == second_ino ? "yes" : "no");
    printf("all-distinct %s\n",
           inherited_ino != first_ino && first_ino != second_ino ? "yes" : "no");
    return 0;
}
