// What Linux publishes on a framebuffer object.
//
// The question this probe answers: `OBJ_GETPROPERTIES` on an fb id - what
// `width`/`height`/`format`/`modifier` are called, their flags, their value
// lists, and what a write to one of them answers. The kernel-side arm under
// test returns an empty list today; this is the shape to replace it with.
//
// Run on a current host against any card with a dumb-buffer path:
//     cc -O2 -o probe_fb_props probe_fb_props.c $(pkg-config --cflags --libs libdrm)
//     ./probe_fb_props /dev/dri/card1

#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#include <drm/drm.h>
#include <drm/drm_fourcc.h>
#include <drm/drm_mode.h>

static void fail(const char *what) {
    fprintf(stderr, "FAIL %s: %s\n", what, strerror(errno));
}

static void dump_property(int fd, uint32_t id) {
    struct drm_mode_get_property p;
    memset(&p, 0, sizeof(p));
    p.prop_id = id;
    if (ioctl(fd, DRM_IOCTL_MODE_GETPROPERTY, &p) != 0) {
        fail("GETPROPERTY size");
        return;
    }

    uint64_t *values = calloc(p.count_values ? p.count_values : 1, sizeof(uint64_t));
    struct drm_mode_property_enum *enums =
        calloc(p.count_enum_blobs ? p.count_enum_blobs : 1, sizeof(*enums));
    p.values_ptr = (uint64_t)(uintptr_t)values;
    p.enum_blob_ptr = (uint64_t)(uintptr_t)enums;
    uint32_t want_values = p.count_values;
    uint32_t want_enums = p.count_enum_blobs;
    if (ioctl(fd, DRM_IOCTL_MODE_GETPROPERTY, &p) != 0) {
        fail("GETPROPERTY fill");
        free(values);
        free(enums);
        return;
    }

    printf("  prop id=%u name=\"%s\" flags=0x%08x count_values=%u count_enums=%u values=",
           id, p.name, p.flags, p.count_values, p.count_enum_blobs);
    for (uint32_t i = 0; i < p.count_values && i < want_values; i++)
        printf("%s0x%llx", i ? "," : "", (unsigned long long)values[i]);
    printf(" enums=");
    for (uint32_t i = 0; i < p.count_enum_blobs && i < want_enums; i++)
        printf("%s{%s=0x%llx}", i ? "," : "", enums[i].name,
               (unsigned long long)enums[i].value);
    printf("\n");
    free(values);
    free(enums);
}

static int props_for(int fd, uint32_t type, uint32_t id) {
    struct drm_mode_obj_get_properties q;
    memset(&q, 0, sizeof(q));
    q.obj_id = id;
    q.obj_type = type;
    if (ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &q) != 0) {
        fail("OBJ_GETPROPERTIES size");
        return -1;
    }
    uint32_t count = q.count_props;
    uint32_t *ids = calloc(count ? count : 1, sizeof(uint32_t));
    uint64_t *vals = calloc(count ? count : 1, sizeof(uint64_t));
    q.props_ptr = (uint64_t)(uintptr_t)ids;
    q.prop_values_ptr = (uint64_t)(uintptr_t)vals;
    if (ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &q) != 0) {
        fail("OBJ_GETPROPERTIES fill");
        free(ids);
        free(vals);
        return -1;
    }
    printf("OBJECT type=0x%08x id=%u count_props=%u\n", type, id, q.count_props);
    for (uint32_t i = 0; i < q.count_props; i++) {
        printf("  value id=%u = 0x%llx\n", ids[i], (unsigned long long)vals[i]);
        dump_property(fd, ids[i]);
    }
    free(ids);
    free(vals);
    return (int)q.count_props;
}

int main(int argc, char **argv) {
    const char *path = argc > 1 ? argv[1] : "/dev/dri/card1";
    int fd = open(path, O_RDWR | O_CLOEXEC);
    if (fd < 0) {
        fail("open");
        return 1;
    }
    printf("card %s\n", path);

    struct drm_mode_create_dumb dumb;
    memset(&dumb, 0, sizeof(dumb));
    dumb.width = 64;
    dumb.height = 64;
    dumb.bpp = 32;
    if (ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB, &dumb) != 0) {
        fail("CREATE_DUMB");
        return 1;
    }
    printf("dumb handle=%u pitch=%u size=%llu\n", dumb.handle, dumb.pitch,
           (unsigned long long)dumb.size);

    struct drm_mode_fb_cmd2 fb;
    memset(&fb, 0, sizeof(fb));
    fb.width = 64;
    fb.height = 64;
    fb.pixel_format = DRM_FORMAT_XRGB8888;
    fb.handles[0] = dumb.handle;
    fb.pitches[0] = dumb.pitch;
    fb.offsets[0] = 0;
    if (ioctl(fd, DRM_IOCTL_MODE_ADDFB2, &fb) != 0) {
        fail("ADDFB2");
        return 1;
    }
    printf("fb id=%u\n", fb.fb_id);

    props_for(fd, DRM_MODE_OBJECT_FB, fb.fb_id);
    props_for(fd, DRM_MODE_OBJECT_ANY, fb.fb_id);

    // A write to an immutable property: Linux's answer, and whether the value
    // it held survives.
    struct drm_mode_obj_set_property set;
    memset(&set, 0, sizeof(set));
    set.obj_id = fb.fb_id;
    set.obj_type = DRM_MODE_OBJECT_FB;
    set.prop_id = 0; // filled below from the list
    // Ask for the list once more to learn width's id.
    struct drm_mode_obj_get_properties q;
    memset(&q, 0, sizeof(q));
    q.obj_id = fb.fb_id;
    q.obj_type = DRM_MODE_OBJECT_FB;
    uint32_t count = 0;
    if (ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &q) == 0) {
        count = q.count_props;
        uint32_t *ids = calloc(count ? count : 1, sizeof(uint32_t));
        uint64_t *vals = calloc(count ? count : 1, sizeof(uint64_t));
        q.props_ptr = (uint64_t)(uintptr_t)ids;
        q.prop_values_ptr = (uint64_t)(uintptr_t)vals;
        if (ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &q) == 0) {
            for (uint32_t i = 0; i < q.count_props; i++) {
                struct drm_mode_get_property p;
                memset(&p, 0, sizeof(p));
                p.prop_id = ids[i];
                if (ioctl(fd, DRM_IOCTL_MODE_GETPROPERTY, &p) == 0 &&
                    strcmp(p.name, "width") == 0) {
                    set.prop_id = ids[i];
                    set.value = vals[i] + 1;
                }
            }
        }
        free(ids);
        free(vals);
    }
    if (set.prop_id) {
        int r = ioctl(fd, DRM_IOCTL_MODE_OBJ_SETPROPERTY, &set);
        printf("OBJ_SETPROPERTY(width=%llu) -> %d errno=%d (%s)\n",
               (unsigned long long)set.value, r, r ? errno : 0,
               r ? strerror(errno) : "ok");
    } else {
        printf("no width property to write\n");
    }

    ioctl(fd, DRM_IOCTL_MODE_RMFB, &fb.fb_id);
    struct drm_mode_destroy_dumb d;
    memset(&d, 0, sizeof(d));
    d.handle = dumb.handle;
    ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB, &d);
    close(fd);
    return 0;
}
