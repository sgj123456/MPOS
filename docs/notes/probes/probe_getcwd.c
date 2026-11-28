// probe_getcwd.c - what does Linux's getcwd(2) report after a chdir that did
// not name the directory canonically? Measure, don't recall.
//
// Build: cc -O2 -o probe_getcwd probe_getcwd.c
// Run:   ./probe_getcwd
//
// The question behind MPOS's docs/uapi/ 5.2 entry: this kernel's cwd is the
// path string `chdir` was handed (lexically normalised), so a chdir through a
// symlink or a descriptor's /proc name reads back as the *argument*; Linux's
// getcwd walks the dentry chain and reports the canonical path. This records
// the whole shape: symlink in the middle and at the end, `..` after a
// symlinked chdir, a descriptor's name, fchdir, the root, and a cwd that has
// been removed underneath the caller.

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static void show(const char *tag) {
    char buf[4096];
    char *r = getcwd(buf, sizeof buf);
    if (!r) {
        printf("  %-42s getcwd -> NULL errno=%d (%s)\n", tag, errno, strerror(errno));
        return;
    }
    printf("  %-42s getcwd -> %s\n", tag, buf);
}

int main(void) {
    system("rm -rf /tmp/gcprobe && mkdir -p /tmp/gcprobe/real/deep && "
           "ln -s /tmp/gcprobe/real /tmp/gcprobe/link");

    printf("== absolute path, no link ==\n");
    if (chdir("/tmp/gcprobe/real") != 0) perror("chdir");
    show("chdir(/tmp/gcprobe/real)");

    printf("== symlink at the end ==\n");
    if (chdir("/tmp/gcprobe/link") != 0) perror("chdir");
    show("chdir(/tmp/gcprobe/link)");

    printf("== symlink in the middle ==\n");
    if (chdir("/tmp/gcprobe/link/deep") != 0) perror("chdir");
    show("chdir(/tmp/gcprobe/link/deep)");

    printf("== `..` taken after a symlinked chdir ==\n");
    if (chdir("..") != 0) perror("chdir");
    show("chdir(..) from link/deep");

    printf("== `..` taken after a plain chdir ==\n");
    if (chdir("/tmp/gcprobe/real/deep") != 0) perror("chdir");
    if (chdir("..") != 0) perror("chdir");
    show("chdir(..) from real/deep");

    printf("== a symlink that crosses to a different parent ==\n");
    system("mkdir -p /tmp/gcprobe2 && ln -sfn /tmp/gcprobe/real/deep /tmp/gcprobe2/xlink");
    if (chdir("/tmp/gcprobe2/xlink") != 0) perror("chdir");
    show("chdir(/tmp/gcprobe2/xlink)");
    if (chdir("..") != 0) perror("chdir");
    show("chdir(..) from xlink");

    printf("== dot components and trailing `..` ==\n");
    if (chdir("/tmp/gcprobe") != 0) perror("chdir");
    if (chdir("./real/./deep/../..") != 0) perror("chdir");
    show("chdir(./real/./deep/../..)");

    printf("== a descriptor's /proc name ==\n");
    int d = open("/tmp/gcprobe/real/deep", O_RDONLY | O_DIRECTORY);
    if (d < 0) {
        perror("open dir");
    } else {
        char nm[64];
        snprintf(nm, sizeof nm, "/proc/self/fd/%d", d);
        if (chdir(nm) != 0) perror("chdir /proc/self/fd");
        show("chdir(/proc/self/fd/<dirfd>)");
        close(d);
    }

    printf("== fchdir through a symlinked descriptor ==\n");
    int s = open("/tmp/gcprobe/link", O_RDONLY | O_DIRECTORY);
    if (s < 0) {
        perror("open link");
    } else {
        if (fchdir(s) != 0) perror("fchdir");
        show("fchdir(open(/tmp/gcprobe/link))");
        close(s);
    }

    printf("== the root ==\n");
    if (chdir("/") != 0) perror("chdir");
    show("chdir(/)");

    printf("== a cwd removed underneath the caller ==\n");
    if (chdir("/tmp/gcprobe/real/deep") != 0) perror("chdir");
    if (rmdir("/tmp/gcprobe/real/deep") != 0) perror("rmdir cwd");
    show("after rmdir of the (empty) cwd");

    printf("== a name that is a file, not a directory ==\n");
    int f = open("/tmp/gcprobe/real/file", O_CREAT | O_RDWR, 0644);
    if (f >= 0) close(f);
    errno = 0;
    int rc = chdir("/tmp/gcprobe/real/file");
    printf("  chdir(file) -> %d (errno=%d %s)\n", rc, errno, strerror(errno));

    system("rm -rf /tmp/gcprobe /tmp/gcprobe2");
    return 0;
}
