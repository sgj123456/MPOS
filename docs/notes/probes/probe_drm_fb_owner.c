// Whose framebuffers does GETRESOURCES list?
//
// Linux's drm_mode_getresources walks `file_priv->fbs`, not the device's
// framebuffer list - so one client's fb is invisible to another. This probe
// measures that on a current host, and what the other client's
// OBJ_GETPROPERTIES answers about an fb it does not own.
//
//     cc -O2 -o probe_drm_fb_owner probe_drm_fb_owner.c $(pkg-config --cflags --libs libdrm)
//     ./probe_drm_fb_owner /dev/dri/card1

#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <unistd.h>

#include <drm/drm.h>
#include <drm/drm_fourcc.h>
#include <drm/drm_mode.h>

static int card(const char *path) {
    int fd = open(path, O_RDWR | O_CLOEXEC);
    if (fd < 0) {
        perror("open");
        exit(1);
    }
    return fd;
}

static int count_fbs(int fd, uint32_t *ids, uint32_t room) {
    struct drm_mode_card_res res;
    memset(&res, 0, sizeof(res));
    if (ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &res) != 0) {
        perror("GETRESOURCES size");
        return -1;
    }
    uint32_t count = res.count_fbs;
    // The first call writes every other count back too; a second call with
    // those counts and null pointers would fault on their put_user. Ask only
    // for the fb list by rebuilding the request.
    memset(&res, 0, sizeof(res));
    res.fb_id_ptr = (uint64_t)(uintptr_t)ids;
    res.count_fbs = room;
    if (ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &res) != 0) {
        perror("GETRESOURCES fill");
        return -1;
    }
    printf("  GETRESOURCES: count_fbs=%u ids=", res.count_fbs);
    for (uint32_t i = 0; i < res.count_fbs; i++)
        printf("%s%u", i ? "," : "", ids[i]);
    printf(" (sizing call said %u)\n", count);
    return (int)res.count_fbs;
}

static uint32_t make_fb(int fd) {
    struct drm_mode_create_dumb dumb;
    memset(&dumb, 0, sizeof(dumb));
    dumb.width = 64;
    dumb.height = 64;
    dumb.bpp = 32;
    if (ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB, &dumb) != 0) {
        perror("CREATE_DUMB");
        exit(1);
    }
    struct drm_mode_fb_cmd2 fb;
    memset(&fb, 0, sizeof(fb));
    fb.width = 64;
    fb.height = 64;
    fb.pixel_format = DRM_FORMAT_XRGB8888;
    fb.handles[0] = dumb.handle;
    fb.pitches[0] = dumb.pitch;
    if (ioctl(fd, DRM_IOCTL_MODE_ADDFB2, &fb) != 0) {
        perror("ADDFB2");
        exit(1);
    }
    return fb.fb_id;
}

static void props(int fd, uint32_t id, const char *who) {
    struct drm_mode_obj_get_properties q;
    memset(&q, 0, sizeof(q));
    q.obj_id = id;
    q.obj_type = DRM_MODE_OBJECT_FB;
    errno = 0;
    int r = ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &q);
    printf("  %s OBJ_GETPROPERTIES(fb %u) -> %d errno=%d (%s)\n", who, id, r,
           r ? errno : 0, r ? strerror(errno) : "ok");
}

int main(int argc, char **argv) {
    const char *path = argc > 1 ? argv[1] : "/dev/dri/card1";
    int fd = card(path);
    printf("card %s (parent)\n", path);

    int pipefd[2];
    if (pipe(pipefd) != 0) {
        perror("pipe");
        return 1;
    }
    pid_t pid = fork();
    if (pid == 0) {
        close(pipefd[0]);
        int cfd = card(path);
        uint32_t fb = make_fb(cfd);
        write(pipefd[1], &fb, sizeof(fb));
        printf("child: made fb %u, its own list follows\n", fb);
        uint32_t ids[16];
        count_fbs(cfd, ids, 16);
        props(cfd, fb, "child: own");
        fflush(stdout);
        sleep(1);
        close(cfd);
        _exit(0);
    }
    close(pipefd[1]);
    uint32_t their_fb = 0;
    if (read(pipefd[0], &their_fb, sizeof(their_fb)) != (ssize_t)sizeof(their_fb)) {
        perror("read");
        return 1;
    }
    close(pipefd[0]);

    // The parent has its own card description open and has made no fb.
    uint32_t ids[16];
    printf("parent: child holds fb %u\n", their_fb);
    count_fbs(fd, ids, 16);
    props(fd, their_fb, "parent: child's");

    // The parent makes one too: each description sees exactly its own.
    uint32_t mine = make_fb(fd);
    printf("parent: made fb %u\n", mine);
    count_fbs(fd, ids, 16);
    props(fd, mine, "parent: own");

    waitpid(pid, NULL, 0);
    printf("parent: after the child closed\n");
    count_fbs(fd, ids, 16);

    close(fd);
    return 0;
}
