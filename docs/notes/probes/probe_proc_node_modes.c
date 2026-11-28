// The host's own answer for every procfs/sysfs node *this kernel* publishes.
//
// The inventory is on this side on purpose: docs/uapi/ §5.2's residual is that
// procfs/sysfs nodes report their kind's default where Linux reports the node's
// own word, and "the node's own word" is only knowable one node at a time. The
// paths below are the ones `src/vfs/procfs.rs` and `src/vfs/sysfs.rs` build (per
// the node inventory), so this doubles as the table the kernel's node kinds are
// checked against.
//
//   cc -O0 -o probe_proc_node_modes probe_proc_node_modes.c && ./probe_proc_node_modes
//
// `lstat` through `syscall(2)`: `stat` would follow the magic links and answer
// about their targets, which is the opposite of the question.
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static void s(const char *path) {
    struct stat st;
    if (syscall(SYS_lstat, path, &st) < 0) {
        printf("%-52s -- %s (errno %d)\n", path, strerror(errno), errno);
        return;
    }
    const char *kind = S_ISDIR(st.st_mode)   ? "dir "
                       : S_ISLNK(st.st_mode) ? "lnk "
                       : S_ISCHR(st.st_mode) ? "chr "
                       : S_ISBLK(st.st_mode) ? "blk "
                       : S_ISFIFO(st.st_mode) ? "fif "
                       : S_ISSOCK(st.st_mode) ? "sck "
                                              : "reg ";
    printf("%-52s %s %04o size=%lld\n", path, kind, (unsigned)(st.st_mode & 07777),
           (long long)st.st_size);
}

int main(void) {
    static const char *paths[] = {
        // --- procfs: the tree and the directories -------------------------
        "/proc",
        "/proc/sys",
        "/proc/sys/kernel",
        "/proc/sys/kernel/random",
        "/proc/sys/kernel/pty",
        "/proc/sys/fs",
        "/proc/sys/net",
        "/proc/sys/net/ipv4",
        "/proc/sys/net/ipv4/conf",
        "/proc/sys/net/ipv4/conf/all",
        "/proc/sys/net/ipv6",
        "/proc/sys/net/ipv6/conf",
        "/proc/net",
        "/proc/bus",
        "/proc/bus/pci",
        "/proc/bus/pci/00",
        "/proc/bus/pci/00/00.0",
        "/proc/self",
        "/proc/thread-self",
        // --- procfs: the generated files -----------------------------------
        "/proc/mounts",
        "/proc/filesystems",
        "/proc/uptime",
        "/proc/meminfo",
        "/proc/cpuinfo",
        "/proc/version",
        "/proc/cmdline",
        "/proc/loadavg",
        "/proc/partitions",
        "/proc/modules",
        "/proc/stat",
        "/proc/devices",
        "/proc/sys/kernel/ostype",
        "/proc/sys/kernel/osrelease",
        "/proc/sys/kernel/version",
        "/proc/sys/kernel/hostname",
        "/proc/sys/kernel/domainname",
        "/proc/sys/kernel/pid_max",
        "/proc/sys/kernel/threads-max",
        "/proc/sys/kernel/ngroups_max",
        "/proc/sys/kernel/panic",
        "/proc/sys/kernel/unprivileged_bpf_disabled",
        "/proc/sys/kernel/random/poolsize",
        "/proc/sys/kernel/random/urandom_min_res_cov",
        "/proc/sys/kernel/random/boot_id",
        "/proc/sys/kernel/pty/max",
        "/proc/sys/kernel/pty/nr",
        "/proc/sys/fs/protected_hardlinks",
        "/proc/sys/fs/protected_symlinks",
        "/proc/sys/net/ipv4/tcp_syncookies",
        "/proc/sys/net/ipv4/tcp_rfc1337",
        "/proc/sys/net/ipv4/ping_group_range",
        "/proc/sys/net/ipv4/conf/all/rp_filter",
        "/proc/sys/net/ipv4/conf/default/accept_redirects",
        "/proc/sys/net/ipv6/conf/all/accept_redirects",
        "/proc/sys/net/ipv6/conf/default/use_tempaddr",
        "/proc/net/tcp",
        "/proc/net/udp",
        "/proc/net/route",
        "/proc/net/dev",
        "/proc/bus/pci/devices",
        // --- procfs: per-process ------------------------------------------
        "/proc/self/stat",
        "/proc/self/statm",
        "/proc/self/maps",
        "/proc/self/mounts",
        "/proc/self/mountinfo",
        "/proc/self/limits",
        "/proc/self/comm",
        "/proc/self/cmdline",
        "/proc/self/environ",
        "/proc/self/status",
        "/proc/self/oom_score_adj",
        "/proc/self/timens_offsets",
        "/proc/self/uid_map",
        "/proc/self/gid_map",
        "/proc/self/setgroups",
        "/proc/self/exe",
        "/proc/self/cwd",
        "/proc/self/root",
        "/proc/self/task",
        "/proc/self/fd",
        "/proc/self/ns",
        "/proc/self/task/<tid>/children",
        "/proc/self/task/<tid>/stat",
        "/proc/self/task/<tid>/comm",
        // --- sysfs ---------------------------------------------------------
        "/sys",
        "/sys/class",
        "/sys/class/block",
        "/sys/class/block/sda",
        "/sys/class/block/sda/dev",
        "/sys/class/block/sda/size",
        "/sys/class/block/sda/sda1",
        "/sys/class/block/sda/sda1/dev",
        "/sys/class/block/sda/sda1/partition",
        "/sys/class/block/sda/sda1/uevent",
        "/sys/class/block/sda/uevent",
        "/sys/class/drm",
        "/sys/class/drm/card0",
        "/sys/class/drm/card0/dev",
        "/sys/class/drm/card0/uevent",
        "/sys/class/drm/renderD128",
        "/sys/class/input",
        "/sys/class/input/event0",
        "/sys/class/input/event0/dev",
        "/sys/devices/virtual/input/input0/name",
        "/sys/devices/virtual/input/input0/uevent",
        "/sys/devices/virtual/input/input0/id/bustype",
        "/sys/devices/virtual/input/input0/capabilities/ev",
        "/sys/bus",
        "/sys/bus/pci",
        "/sys/bus/pci/devices/0000:00:00.0/vendor",
        "/sys/bus/pci/devices/0000:00:00.0/device",
        "/sys/bus/pci/devices/0000:00:00.0/class",
        "/sys/bus/pci/devices/0000:00:00.0/irq",
        "/sys/bus/pci/devices/0000:00:00.0/modalias",
        "/sys/bus/pci/devices/0000:00:00.0/resource",
        "/sys/bus/pci/devices/0000:00:00.0/enable",
        "/sys/bus/pci/devices/0000:00:00.0/power_state",
        "/sys/bus/pci/devices/0000:00:00.0/config",
        "/sys/bus/pci/devices/0000:00:00.0/uevent",
        "/sys/bus/pci/devices/0000:00:00.0/subsystem",
        "/sys/bus/pci/drivers",
        "/sys/dev",
        "/sys/dev/char",
        "/sys/dev/block",
        "/sys/kernel",
        "/sys/kernel/ostype",
        "/sys/devices/virtual/virtio-gpu",
    };
    for (unsigned i = 0; i < sizeof paths / sizeof *paths; i++) s(paths[i]);
    // /sys/module and /sys/fs are not built here; /sys/devices is.
    s("/sys/devices");
    s("/sys/bus/pci/devices");
    return 0;
}
