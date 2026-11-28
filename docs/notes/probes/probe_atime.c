#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static double stat_atime(const char *path) {
    struct stat st;
    if (stat(path, &st) != 0) {
        perror("stat");
        exit(2);
    }
    return (double)st.st_atim.tv_sec + st.st_atim.tv_nsec / 1e9;
}

static void set_times(const char *path, time_t atime, time_t mtime) {
    struct timespec ts[2] = {
        {.tv_sec = atime, .tv_nsec = 0},
        {.tv_sec = mtime, .tv_nsec = 0},
    };
    if (utimensat(AT_FDCWD, path, ts, 0) != 0) {
        perror("utimensat");
        exit(2);
    }
}

static void write_file(const char *path) {
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        perror("open create");
        exit(2);
    }
    write(fd, "hello", 5);
    close(fd);
}

static double read_file(const char *path, int flags) {
    char buf[16];
    int fd = open(path, flags);
    if (fd < 0) {
        return -errno;
    }
    read(fd, buf, sizeof buf);
    close(fd);
    return stat_atime(path);
}

int main(int argc, char **argv) {
    if (argc != 2) {
        return 1;
    }
    const char *path = argv[1];

    write_file(path);
    double t0 = stat_atime(path);
    usleep(1100 * 1000); /* a second later, so any stamp is distinguishable */
    double after_plain = read_file(path, O_RDONLY);
    printf("relatime, fresh file: atime moved=%d\n", after_plain > t0 + 0.5);

    time_t now = time(NULL);
    set_times(path, now - 100, now);
    double before = stat_atime(path);
    usleep(1100 * 1000);
    double after_old = read_file(path, O_RDONLY);
    printf("relatime, atime older than mtime: before=%.0f after=%.0f moved=%d\n",
           before, after_old, after_old > before + 0.5);

    now = time(NULL);
    set_times(path, now - 100, now);
    before = stat_atime(path);
    double after_noatime = read_file(path, O_RDONLY | O_NOATIME);
    printf("O_NOATIME, atime older than mtime: before=%.0f after=%.0f moved=%d\n",
           before, after_noatime, after_noatime > before + 0.5);

    /* A non-owner asking for O_NOATIME. */
    if (chmod(path, 0644) != 0) {
        perror("chmod");
    }
    int fds[2];
    pipe(fds);
    pid_t pid = fork();
    if (pid == 0) {
        close(fds[0]);
        if (setresgid(65534, 65534, 65534) != 0 ||
            setresuid(65534, 65534, 65534) != 0) {
            int e = errno;
            write(fds[1], &e, sizeof e);
            _exit(0);
        }
        int fd = open(path, O_RDONLY | O_NOATIME);
        int answer = fd >= 0 ? 0 : errno;
        if (fd >= 0) {
            close(fd);
        }
        write(fds[1], &answer, sizeof answer);
        _exit(0);
    }
    close(fds[1]);
    int answer = -1;
    read(fds[0], &answer, sizeof answer);
    close(fds[0]);
    waitpid(pid, NULL, 0);
    printf("a non-owner's O_NOATIME: errno=%d\n", answer);
    return 0;
}