// Measure Linux's PCIe extended configuration space through the files that
// publish it: which functions have it, how big the file is, and what a read
// above 0xff answers - on a PCIe function and on a conventional one.
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int pcie_cap(const unsigned char *cfg) {
    if ((cfg[0x06] & 0x10) == 0) {
        return 0;
    }
    unsigned off = cfg[0x34] & 0xfc;
    for (int guard = 0; guard < 48; guard++) {
        if (off < 0x40 || off > 0xfc) {
            return 0;
        }
        unsigned id = cfg[off];
        unsigned next = cfg[off + 1] & 0xfc;
        if (id == 0x10) {
            return 1;
        }
        if (next == 0 || next <= off) {
            return 0;
        }
        off = next;
    }
    return 0;
}

static void dump_ext(const char *path, int fd) {
    unsigned char hdr[4];
    unsigned off = 0x100;
    printf("    ext:");
    for (int guard = 0; guard < 16; guard++) {
        ssize_t n = pread(fd, hdr, 4, off);
        if (n != 4) {
            printf(" [%#x n=%zd errno=%d]", off, n, errno);
            break;
        }
        unsigned id = hdr[0] | hdr[1] << 8;
        unsigned ver = (hdr[2] >> 0) & 0xf;
        unsigned next = ((hdr[2] >> 4) & 0xf) | hdr[3] << 4;
        printf(" [%#x id=%#x v=%u next=%#x]", off, id, ver, next * 4);
        if (id == 0 || next == 0) {
            break;
        }
        off = next * 4;
    }
    printf("\n");
}

static void report(const char *path) {
    unsigned char cfg[256];
    struct stat st;
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        printf("%s: open errno=%d\n", path, errno);
        return;
    }
    fstat(fd, &st);
    ssize_t n = pread(fd, cfg, sizeof cfg, 0);
    int pcie = n == (ssize_t)sizeof cfg && pcie_cap(cfg);
    printf("%s size=%lld pcie=%d\n", path, (long long)st.st_size, pcie);

    unsigned char b[16];
    errno = 0;
    ssize_t got = pread(fd, b, 8, 0x100);
    printf("    pread@0x100: %zd errno=%d", got, errno);
    for (ssize_t i = 0; i < got && i < 8; i++) {
        printf(" %02x", b[i]);
    }
    printf("\n");
    if (pcie && got == 8) {
        dump_ext(path, fd);
        errno = 0;
        unsigned char one = 0;
        got = pread(fd, &one, 1, 0xfff);
        printf("    pread@0xfff: %zd errno=%d v=%02x\n", got, errno, one);
        errno = 0;
        got = pread(fd, &one, 1, 0x1000);
        printf("    pread@0x1000: %zd errno=%d v=%02x\n", got, errno, one);
        errno = 0;
        got = pread(fd, b, 16, 0xff8);
        printf("    pread@0xff8 x16: %zd errno=%d\n", got, errno);
    }
    close(fd);
}

int main(void) {
    DIR *d = opendir("/sys/bus/pci/devices");
    struct dirent *e;
    while ((e = readdir(d)) != NULL) {
        if (e->d_name[0] == '.') {
            continue;
        }
        char path[512];
        snprintf(path, sizeof path, "/sys/bus/pci/devices/%s/config", e->d_name);
        report(path);
    }
    closedir(d);

    printf("--- /proc/bus/pci/00/00.0 and 00/00.2\n");
    report("/proc/bus/pci/00/00.0");
    report("/proc/bus/pci/00/00.2");
    return 0;
}
