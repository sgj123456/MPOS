// What is `struct statfs`'s `f_fsid`, on a real Linux, in terms of things a
// file already answers?  Every claim below about the field is a claim about a
// number another door hands out, so each row prints both:
//
//   fstat's st_dev           -- the device number the open recorded
//   statfs(path) f_fsid.val  -- the pair the same file's filesystem reports
//   the vanishing doses      -- huge_encode_dev(st_dev) for comparison
//
// `huge_encode_dev` is what Linux's own man page spells for `f_fsid` where a
// filesystem does not mint one: statfs(2) says "[f_fsid] is ... unspecified"
// and the kernel fills it from the superblock's device.
#include <asm/errno.h>
#include <err.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/types.h>
#include <unistd.h>

// Linux's kernel-side encoding (include/linux/kdev_t.h), spelled here rather
// than guessed: new_encode_dev(). 30 bits of major/minor packed into one u32.
static uint64_t host_huge_encode_dev(dev_t dev) {
  unsigned int major = ((dev >> 8) & 0xfff) | ((dev >> 32) & ~0xfff);
  unsigned int minor = (dev & 0xff) | ((dev >> 12) & ~0xff);
  if ((dev & 0xfffffe00) == 0xfff00) return 0; // the old-format escape
  return (((uint64_t)minor & 0xff) | (((uint64_t)major & 0xfff) << 8) |
          ((uint64_t)(minor & ~0xff) << 12) | ((uint64_t)(major & ~0xfff) << 32));
}

static void row(const char *what, const char *p) {
  struct stat st;
  struct statfs sf;
  int fd = open(p, O_RDONLY);

  printf("%-22s %s\n", what, p);
  if (fd >= 0) {
    if (fstat(fd, &st) == 0)
      printf("   fstat    st_dev=0x%llx (%u:%u)\n", (unsigned long long)st.st_dev,
             (unsigned)((st.st_dev >> 8) & 0xfff), (unsigned)(st.st_dev & 0xff));
    else
      printf("   fstat    errno=%d %s\n", errno, strerror(errno));
  } else {
    printf("   open     errno=%d %s\n", errno, strerror(errno));
  }

  if (statfs(p, &sf) != 0) {
    printf("   statfs   errno=%d %s\n", errno, strerror(errno));
    return;
  }
  int oldfsid[2];
  struct statfs old;
  memcpy(&old, &sf, sizeof(old));
  oldfsid[0] = sf.f_fsid.__val[0];
  oldfsid[1] = sf.f_fsid.__val[1];
  printf("   statfs   f_type=0x%08lx f_fsid=0x%08x%08x\n", (unsigned long)sf.f_type,
         (unsigned)oldfsid[1], (unsigned)oldfsid[0]);
  if (fd >= 0) {
    struct statfs ff;
    if (fstatfs(fd, &ff) == 0)
      printf("   fstatfs  f_fsid=0x%08x%08x %s\n", (unsigned)ff.f_fsid.__val[1],
             (unsigned)ff.f_fsid.__val[0],
             (ff.f_fsid.__val[0] == oldfsid[0] && ff.f_fsid.__val[1] == oldfsid[1])
                 ? "agree"
                 : "DISAGREE");
    else
      printf("   fstatfs  errno=%d %s\n", errno, strerror(errno));
  }
  if (fstat(fd, &st) == 0) {
    unsigned long long enc = host_huge_encode_dev(st.st_dev);
    printf("   encoded  st_dev=0x%llx  %s\n", enc,
           (enc == (((unsigned long long)(unsigned)oldfsid[1] << 32) |
                    (unsigned)oldfsid[0]))
               ? "MATCHES f_fsid"
               : "differs from f_fsid");
  }
  if (fd >= 0) close(fd);
  printf("\n");
}

int main(void) {
  printf("sizeof(struct statfs) = %zu, offsetof(f_fsid) = %zu, sizeof(f_fsid) = %zu\n\n",
         sizeof(struct statfs), __builtin_offsetof(struct statfs, f_fsid),
         sizeof(((struct statfs *)0)->f_fsid));

  row("root", "/");
  row("a file in root", "/etc/hostname");
  row("procfs mountpoint", "/proc");
  row("a file inside proc", "/proc/self/status");
  row("shm tmpfs", "/dev/shm");
  row("a file inside shm", "/dev/shm/.probe-fsid");
  row("sysfs", "/sys");
  row("tmp", "/tmp");

  return 0;
}
