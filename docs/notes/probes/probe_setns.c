/* What does this host's Linux answer for the namespace surface, so that
 * MNT step 2 (`setns` + `/proc/<pid>/ns/*`) is written against measurements
 * rather than against a remembered shape?
 *
 * Measured here, in the order the two halves are built:
 *
 *   1. the DIRECTORY: what /proc/self/ns holds, what each name is (symlink?),
 *      what it reads back as, and its mode and owner;
 *   2. OPENING one: a magic link gives a descriptor for the *namespace*, not
 *      for the link's text;
 *   3. JOINING the namespace the caller is ALREADY in, which is the one case a
 *      gate can serve today: `nstype` equal, `nstype` 0, and a mismatch;
 *   4. what is refused and with what: a non-namespace descriptor, a bad
 *      number, and a kind this kernel has no second instance of.
 *
 * The result is the shape `setns` and the `/proc/<pid>/ns` tree must have;
 * anything the sandbox refuses to let this probe reach is printed as the
 * refusal it gave, since a number this probe could not take is not a
 * measurement of Linux.
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static int rc(long r) {
    return r < 0 ? -errno : (int)r;
}

static const char *clone_name(int flag) {
    switch (flag) {
    case 0: return "0(any)";
    case CLONE_NEWNS: return "NEWNS";
    case CLONE_NEWUTS: return "NEWUTS";
    case CLONE_NEWPID: return "NEWPID";
    case CLONE_NEWNET: return "NEWNET";
    case CLONE_NEWIPC: return "NEWIPC";
    case CLONE_NEWUSER: return "NEWUSER";
    default: return "?";
    }
}

static int setns_fd(int fd, int nstype) {
    errno = 0;
    return rc(syscall(SYS_setns, fd, nstype));
}

int main(void) {
    printf("== the directory /proc/self/ns ==\n");
    DIR *d = opendir("/proc/self/ns");
    if (!d) {
        printf("opendir refused: %d\n", errno);
        return 1;
    }
    struct dirent *e;
    while ((e = readdir(d)) != NULL) {
        if (e->d_name[0] == '.') {
            continue;
        }
        char path[256];
        snprintf(path, sizeof path, "/proc/self/ns/%s", e->d_name);
        char target[256];
        ssize_t n = readlink(path, target, sizeof target - 1);
        target[n < 0 ? 0 : n] = 0;
        struct stat st;
        int stat_r = lstat(path, &st);
        printf("  %-16s type=%u readlink=%s lstat=%d mode=%o uid=%u\n",
               e->d_name, e->d_type, n < 0 ? "(failed)" : target, stat_r,
               stat_r == 0 ? (unsigned)(st.st_mode & 07777) : 0u,
               stat_r == 0 ? (unsigned)st.st_uid : 0u);
    }
    closedir(d);

    printf("== opening one, and joining what it names ==\n");
    int mnt = open("/proc/self/ns/mnt", O_RDONLY | O_CLOEXEC);
    printf("  open(mnt) = %d\n", mnt < 0 ? -errno : mnt);
    int uts = open("/proc/self/ns/uts", O_RDONLY | O_CLOEXEC);
    printf("  open(uts) = %d\n", uts < 0 ? -errno : uts);
    int pidns = open("/proc/self/ns/pid", O_RDONLY | O_CLOEXEC);
    printf("  open(pid) = %d\n", pidns < 0 ? -errno : pidns);
    if (mnt >= 0) {
        struct stat st;
        printf("  fstat(mnt) = %d mode=%o ino=%llu\n", fstat(mnt, &st),
               (unsigned)(st.st_mode & 07777), (unsigned long long)st.st_ino);
        {
            char b[8];
            errno = 0;
            long rd = read(mnt, b, sizeof b);
            printf("  read(mnt, 8) = %ld errno=%d\n", rd, errno);
            errno = 0;
            long wr = write(mnt, "x", 1);
            printf("  write(mnt, 1) = %ld errno=%d\n", wr, errno);
            errno = 0;
            long sk = lseek(mnt, 0, SEEK_CUR);
            printf("  lseek(mnt) = %ld errno=%d\n", sk, errno);
        }
        printf("  setns(mnt, %-10s) = %d\n", clone_name(CLONE_NEWNS),
               setns_fd(mnt, CLONE_NEWNS));
        printf("  setns(mnt, %-10s) = %d\n", clone_name(0), setns_fd(mnt, 0));
        printf("  setns(mnt, %-10s) = %d\n", clone_name(CLONE_NEWUTS),
               setns_fd(mnt, CLONE_NEWUTS));
        printf("  setns(mnt, %-10s) = %d\n", clone_name(CLONE_NEWPID),
               setns_fd(mnt, CLONE_NEWPID));
    }
    if (uts >= 0) {
        printf("  setns(uts, %-10s) = %d\n", clone_name(CLONE_NEWUTS),
               setns_fd(uts, CLONE_NEWUTS));
    }
    if (pidns >= 0) {
        printf("  setns(pid, %-10s) = %d\n", clone_name(CLONE_NEWPID),
               setns_fd(pidns, CLONE_NEWPID));
    }

    printf("== what is refused ==\n");
    int pipefd[2];
    if (pipe(pipefd) == 0) {
        printf("  setns(pipe, %-10s) = %d\n", clone_name(CLONE_NEWNS),
               setns_fd(pipefd[0], CLONE_NEWNS));
    }
    int plain = open("/etc/hostname", O_RDONLY);
    if (plain < 0) {
        plain = open("/etc/hosts", O_RDONLY);
    }
    if (plain >= 0) {
        printf("  setns(plain file, %-10s) = %d\n", clone_name(CLONE_NEWNS),
               setns_fd(plain, CLONE_NEWNS));
    }
    int dir = open("/tmp", O_RDONLY | O_DIRECTORY);
    if (dir >= 0) {
        printf("  setns(directory, %-10s) = %d\n", clone_name(CLONE_NEWNS),
               setns_fd(dir, CLONE_NEWNS));
    }
    printf("  setns(bad number, %-10s) = %d\n", clone_name(CLONE_NEWNS),
           setns_fd(9999, CLONE_NEWNS));
    printf("  setns(mnt, %-10s) = %d\n", "junk flag 0x10000000",
           setns_fd(mnt, 0x10000000));

    printf("  setns(mnt, %-10s) = %d\n", "NEWNS|NEWUTS",
           setns_fd(mnt, CLONE_NEWNS | CLONE_NEWUTS));
    printf("  setns(uts, %-10s) = %d\n", "NEWNS|NEWUTS",
           setns_fd(uts, CLONE_NEWNS | CLONE_NEWUTS));

    printf("== another process's namespaces, and a kind this kernel has not ==\n");
    int pid1 = open("/proc/1/ns/mnt", O_RDONLY | O_CLOEXEC);
    printf("  open(/proc/1/ns/mnt) = %d\n", pid1 < 0 ? -errno : pid1);
    if (pid1 >= 0) {
        printf("  setns(pid1 mnt, %-10s) = %d\n", clone_name(CLONE_NEWNS),
               setns_fd(pid1, CLONE_NEWNS));
    }
    char dead[64];
    snprintf(dead, sizeof dead, "/proc/%d/ns/mnt", 999999);
    printf("  open(%s) = %d\n", dead, open(dead, O_RDONLY) < 0 ? -errno : 0);

    return 0;
}
