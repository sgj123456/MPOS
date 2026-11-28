/*
 * The cursor plane, driven by hand - no weston, no GL, no Mesa.
 *
 * Why: everything measured so far went through the compositor, so a miss could
 * be weston's fill, Mesa's BO, or this kernel's plane. This probe removes the
 * first two: it is one process that owns the card, makes a 64x64 dumb buffer,
 * fills it itself, binds it to the cursor plane, and then asks three questions
 * the host's own cursor bitmap answers.
 *
 *   P1  fill it opaque red,  bind it          -> does a filled buffer show?
 *   P2  fill it green 32x32, MOVE only        -> does a move re-read guest pages?
 *   P3  fill it opaque blue, bind it again    -> does a re-bind re-read them?
 *
 * The read-back is QEMU's VNC cursor pseudo-encoding, which re-sends the host's
 * pointer bitmap on every UPDATE_CURSOR - so the host's answer is observed, not
 * inferred from a screenshot the cursor is not part of.
 *
 * P2 is the one that decides the kernel's fix. If the host keeps showing P1's
 * red through P2's move, then UPDATE_CURSOR alone does not re-read the
 * resource's backing and the transfer has to be repeated on every post; if it
 * turns green, the kernel's re-post is enough and the search moves elsewhere.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#include <sys/wait.h>

#define DRM_IOCTL_BASE 'd'
#define DRM_IO(nr) _IO(DRM_IOCTL_BASE, nr)
#define DRM_IOWR(nr, type) _IOWR(DRM_IOCTL_BASE, nr, type)

#define SET_MASTER DRM_IO(0x1e)
#define MODE_CURSOR2 DRM_IOWR(0xbb, struct drm_mode_cursor2)
#define MODE_CREATE_DUMB DRM_IOWR(0xb2, struct drm_mode_create_dumb)
#define MODE_MAP_DUMB DRM_IOWR(0xb3, struct drm_mode_map_dumb)
#define MODE_ADDFB2 DRM_IOWR(0xb8, struct drm_mode_fb_cmd2)

/* height@0 width@4 bpp@8 flags@12 handle@16 pitch@20 size@24(u64) */
struct drm_mode_create_dumb {
    uint32_t height, width, bpp, flags;
    uint32_t handle, pitch;
    uint64_t size;
};
/* handle@0 pad@4 offset@8(u64) */
struct drm_mode_map_dumb {
    uint32_t handle, pad;
    uint64_t offset;
};
/* fb_id@0 width@4 height@8 pixel_format@12 flags@16 handles[4]@20
   pitches[4]@36 offsets[4]@52 modifier[4]@72 - the u64 array cannot begin at
   68, so there are four bytes of padding there and the struct is 104 long. */
struct drm_mode_fb_cmd2 {
    uint32_t fb_id, width, height, pixel_format, flags;
    uint32_t handles[4], pitches[4], offsets[4];
    uint32_t pad;
    uint64_t modifier[4];
};
/* flags@0 crtc_id@4 x@8 y@12 width@16 height@20 handle@24 hot_x@28 hot_y@32 */
struct drm_mode_cursor2 {
    uint32_t flags, crtc_id;
    int32_t x, y;
    uint32_t width, height, handle;
    int32_t hot_x, hot_y;
};

#define CURSOR_BO 0x01
#define CURSOR_MOVE 0x02
#define CRTC_ID 34u
#define ARGB8888 0x34325241u /* fourcc('A','R','2','4') */

static FILE *logf;
static double t0;

static double now(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec + ts.tv_nsec / 1e9;
}

static void say(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    if (logf) { vfprintf(logf, fmt, ap); fputc('\n', logf); fflush(logf); }
    va_end(ap);
}

/* The buffer is 64x64 of ARGB8888: 16 KiB, four pages. */
#define W 64
#define H 64
#define SZ (W * H * 4)

static int fd;
static uint32_t handle, pitch;
static void *map;

static void fill(uint32_t rgba, int only_quadrant) {
    uint32_t *p = map;
    for (unsigned y = 0; y < H; y++)
        for (unsigned x = 0; x < W; x++)
            p[y * W + x] = (only_quadrant && (x >= 32 || y >= 32)) ? 0u : rgba;
    msync(map, SZ, MS_SYNC);
}

static void post(uint32_t flags, int32_t x, int32_t y, uint32_t fb) {
    struct drm_mode_cursor2 c;
    memset(&c, 0, sizeof c);
    c.flags = flags;
    c.crtc_id = CRTC_ID;
    c.x = x;
    c.y = y;
    c.width = W;
    c.height = H;
    c.handle = fb;
    int rc = ioctl(fd, MODE_CURSOR2, &c);
    say("  post flags=%u x=%d y=%d fb=%u -> rc=%d (errno %d)",
        flags, x, y, fb, rc, rc ? errno : 0);
}

int main(void) {
    logf = fopen("/root/curprobe.log", "w");
    if (!logf) return 1;
    setvbuf(logf, NULL, _IONBF, 0);
    t0 = now();
    say("@@@CURPROBE t0");

    fd = open("/dev/dri/card0", O_RDWR);
    if (fd < 0) { say("open card0: %s", strerror(errno)); return 1; }
    /* No SET_MASTER. This kernel binds the master to a console and refuses
       presentation requests from one that is not in KD_GRAPHICS, so taking the
       master from a boot script with no controlling terminal would bind it to a
       text console and get every MODE_CURSOR2 refused EACCES (measured). With
       nobody holding the card at all the presentation ioctls are served, which
       is the state a machine that has never run a compositor is in. */
    int rc;

    struct drm_mode_create_dumb cd;
    memset(&cd, 0, sizeof cd);
    cd.width = W; cd.height = H; cd.bpp = 32;
    rc = ioctl(fd, MODE_CREATE_DUMB, &cd);
    if (rc) { say("CREATE_DUMB: %s", strerror(errno)); return 1; }
    handle = cd.handle; pitch = cd.pitch;
    say("CREATE_DUMB handle=%u pitch=%u size=%llu", handle, pitch,
        (unsigned long long)cd.size);

    struct drm_mode_map_dumb md;
    memset(&md, 0, sizeof md);
    md.handle = handle;
    rc = ioctl(fd, MODE_MAP_DUMB, &md);
    if (rc) { say("MAP_DUMB: %s", strerror(errno)); return 1; }
    map = mmap(NULL, SZ, PROT_READ | PROT_WRITE, MAP_SHARED, fd, md.offset);
    if (map == MAP_FAILED) { say("mmap: %s", strerror(errno)); return 1; }
    say("mmap at %p (offset %llu)", map, (unsigned long long)md.offset);

    struct drm_mode_fb_cmd2 fb;
    memset(&fb, 0, sizeof fb);
    fb.width = W; fb.height = H; fb.pixel_format = ARGB8888;
    fb.handles[0] = handle; fb.pitches[0] = pitch; fb.offsets[0] = 0;
    rc = ioctl(fd, MODE_ADDFB2, &fb);
    if (rc) { say("ADDFB2: %s", strerror(errno)); return 1; }
    say("ADDFB2 -> fb_id=%u", fb.fb_id);

    /* P1: opaque red, bound. */
    say("P1 t+%.1f fill opaque red, bind", now() - t0);
    fill(0xFFFF0000u, 0);
    post(CURSOR_BO | CURSOR_MOVE, 100, 100, fb.fb_id);
    sleep(6);

    /* P2: green 32x32, MOVE only - the same fb_id, so the kernel takes its
       "same image" path. */
    say("P2 t+%.1f fill green quadrant, MOVE only", now() - t0);
    fill(0xFF00FF00u, 1);
    post(CURSOR_MOVE, 200, 200, fb.fb_id);
    sleep(6);

    /* P3: opaque blue, bound again - still the same fb_id, so still the "same
       image" path, but now with pixels that were never transferred. */
    say("P3 t+%.1f fill opaque blue, re-bind", now() - t0);
    fill(0xFF0000FFu, 0);
    post(CURSOR_BO | CURSOR_MOVE, 300, 300, fb.fb_id);
    sleep(6);

    /* P4: a brand-new framebuffer over the same, now-blue, buffer - the path
       that always re-creates and re-transfers. */
    struct drm_mode_fb_cmd2 fb2 = fb;
    fb2.fb_id = 0;
    rc = ioctl(fd, MODE_ADDFB2, &fb2);
    say("ADDFB2 (second) -> fb_id=%u rc=%d", fb2.fb_id, rc);
    if (!rc) {
        say("P4 t+%.1f bind the second fb over the blue buffer", now() - t0);
        post(CURSOR_BO | CURSOR_MOVE, 400, 400, fb2.fb_id);
        sleep(6);
    }

    /* P5..P7: the same thing on handles 2, 3 and 4.
     *
     * Why: the phases above all ran on handle 1 and all worked. Weston's two
     * cursor buffers are handles 2 and 3, and every transfer the kernel makes
     * for them carries zeroes even though weston's own `gbm_bo_write` returns
     * success - so the question is whether the *slot* is what differs. The
     * mmap offset encodes the slot (`handle * PAGES_PER_BUFFER * PAGE`), so a
     * decode that is right for the first slot and wrong later would look
     * exactly like this: a mapping that succeeds and aliases nothing. */
    static const uint32_t colours[3] = {0xFF00FF00u, 0xFF0000FFu, 0xFFFFFFFFu};
    static const char *names[3] = {"green", "blue", "white"};
    for (int k = 0; k < 3; k++) {
        struct drm_mode_create_dumb d2;
        memset(&d2, 0, sizeof d2);
        d2.width = W; d2.height = H; d2.bpp = 32;
        int rc2 = ioctl(fd, MODE_CREATE_DUMB, &d2);
        if (rc2) { say("CREATE_DUMB %d: %s", k, strerror(errno)); break; }
        struct drm_mode_map_dumb m2;
        memset(&m2, 0, sizeof m2);
        m2.handle = d2.handle;
        rc2 = ioctl(fd, MODE_MAP_DUMB, &m2);
        if (rc2) { say("MAP_DUMB %d: %s", k, strerror(errno)); break; }
        void *mp = mmap(NULL, SZ, PROT_READ | PROT_WRITE, MAP_SHARED, fd, m2.offset);
        if (mp == MAP_FAILED) { say("mmap %d: %s", k, strerror(errno)); break; }
        /* Fill through this buffer's own mapping, then read it back: a mapping
           that aliases nothing answers zero here. */
        uint32_t *p = mp;
        for (unsigned i = 0; i < W * H; i++) p[i] = colours[k];
        msync(mp, SZ, MS_SYNC);
        uint32_t first = p[0];
        struct drm_mode_fb_cmd2 f2;
        memset(&f2, 0, sizeof f2);
        f2.width = W; f2.height = H; f2.pixel_format = ARGB8888;
        f2.handles[0] = d2.handle; f2.pitches[0] = d2.pitch; f2.offsets[0] = 0;
        rc2 = ioctl(fd, MODE_ADDFB2, &f2);
        say("P%d handle=%u off=%llu first=%08x fb=%u rc=%d", 5 + k, d2.handle,
            (unsigned long long)m2.offset, first, f2.fb_id, rc2);
        if (!rc2) {
            post(CURSOR_BO | CURSOR_MOVE, 120 + 60 * k, 120 + 60 * k, f2.fb_id);
            sleep(5);
        }
    }

    /* P8: what weston asks for. It maps its cursor buffer with PROT_WRITE
       alone - measured (an ioctl/mmap interposer logged prot=0x2 for the two
       64x64 cursor buffers) - and the kernel's own fault report then said the
       VMA was r--u while a write landed on it. Whether a PROT_WRITE-only
       mapping of a dumb buffer accepts a write is the question, asked with no
       compositor in the way. */
    {
        struct drm_mode_create_dumb d8;
        memset(&d8, 0, sizeof d8);
        d8.width = W; d8.height = H; d8.bpp = 32;
        int rc8 = ioctl(fd, MODE_CREATE_DUMB, &d8);
        if (rc8 == 0) {
            struct drm_mode_map_dumb m8;
            memset(&m8, 0, sizeof m8);
            m8.handle = d8.handle;
            if (ioctl(fd, MODE_MAP_DUMB, &m8) == 0) {
                void *mp8 = mmap(NULL, SZ, PROT_WRITE, MAP_SHARED, fd, m8.offset);
                say("P8 handle=%u prot=WRITE-only mmap=%s", d8.handle,
                    mp8 == MAP_FAILED ? strerror(errno) : "ok");
                if (mp8 != MAP_FAILED) {
                    memset(mp8, 0xA5, SZ);
                    msync(mp8, SZ, MS_SYNC);
                    say("P8 write done, first byte read back=%02x",
                        *((volatile unsigned char *)mp8));
                    /* And now through a fresh read-only mapping, which is what
                       the display side sees. */
                    struct drm_mode_map_dumb m9;
                    memset(&m9, 0, sizeof m9);
                    m9.handle = d8.handle;
                    if (ioctl(fd, MODE_MAP_DUMB, &m9) == 0) {
                        void *r8 = mmap(NULL, SZ, PROT_READ, MAP_SHARED, fd, m9.offset);
                        if (r8 != MAP_FAILED) {
                            unsigned nz = 0;
                            unsigned char *b = r8;
                            for (unsigned j = 0; j < SZ; j++) if (b[j]) nz++;
                            say("P8 a reader sees nz=%u first=%02x", nz, b[0]);
                            munmap(r8, SZ);
                        }
                    }
                    munmap(mp8, SZ);
                }
            }
        }
    }

    /* P9: the write-only mapping, read from *another process*.
     *
     * Why this and not P8: P8 wrote and read in the same process, and a reader
     * saw the bytes. Weston writes in one process and the display side reads
     * through a mapping another process made - and `frame_backed` is a
     * property of the *inode*, so the two mappings must resolve to the same
     * frames whatever the process. If they do not, this is where it shows. */
    {
        struct drm_mode_create_dumb d9;
        memset(&d9, 0, sizeof d9);
        d9.width = W; d9.height = H; d9.bpp = 32;
        int rc9 = ioctl(fd, MODE_CREATE_DUMB, &d9);
        if (rc9 == 0) {
            struct drm_mode_map_dumb m9b;
            memset(&m9b, 0, sizeof m9b);
            m9b.handle = d9.handle;
            if (ioctl(fd, MODE_MAP_DUMB, &m9b) == 0) {
                void *mp9 = mmap(NULL, SZ, PROT_WRITE, MAP_SHARED, fd, m9b.offset);
                say("P9 handle=%u prot=WRITE-only mmap=%s", d9.handle,
                    mp9 == MAP_FAILED ? strerror(errno) : "ok");
                if (mp9 != MAP_FAILED) {
                    memset(mp9, 0x5A, SZ);
                    msync(mp9, SZ, MS_SYNC);
                    uint32_t h = d9.handle;
                    pid_t kid = fork();
                    if (kid == 0) {
                        sleep(1);
                        int fd3 = open("/dev/dri/card0", O_RDWR);
                        struct drm_mode_map_dumb m9c;
                        memset(&m9c, 0, sizeof m9c);
                        m9c.handle = h;
                        if (ioctl(fd3, MODE_MAP_DUMB, &m9c) == 0) {
                            void *r9 = mmap(NULL, SZ, PROT_READ, MAP_SHARED, fd3,
                                            m9c.offset);
                            if (r9 != MAP_FAILED) {
                                unsigned nz = 0;
                                unsigned char *b = r9;
                                for (unsigned j = 0; j < SZ; j++) if (b[j]) nz++;
                                say("P9 child sees nz=%u first=%02x (parent wrote 5a)",
                                    nz, b[0]);
                                munmap(r9, SZ);
                            } else {
                                say("P9 child mmap: %s", strerror(errno));
                            }
                        } else {
                            say("P9 child map_dumb: %s", strerror(errno));
                        }
                        _exit(0);
                    }
                    int st = 0;
                    waitpid(kid, &st, 0);
                    say("P9 child exited rc=%d", WIFEXITED(st) ? WEXITSTATUS(st) : -1);
                    munmap(mp9, SZ);
                }
            }
        }
    }

    say("@@@CURPROBE done t+%.1f", now() - t0);
    fclose(logf);
    return 0;
}
