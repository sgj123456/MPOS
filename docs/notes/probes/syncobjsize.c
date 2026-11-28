// Sizes and offsets for the sync-object records t-drm-sync moves with.
// Compiled against this host's installed Linux uapi headers, which are the
// authority - a shape no alignment can produce is an invented shape.
#include <stdio.h>
#include <stddef.h>
#include <drm/drm.h>
#include <drm/drm_mode.h>

int main(void) {
#define S(T) printf("sizeof(" #T ") = %zu\n", sizeof(struct T))
#define O(T, F) printf("  offsetof(" #T "." #F ") = %zu\n", offsetof(struct T, F))
#define C(N) printf("%s = 0x%x\n", #N, (unsigned)(N))

    S(drm_syncobj_create);
    O(drm_syncobj_create, handle);
    O(drm_syncobj_create, flags);

    S(drm_syncobj_destroy);
    O(drm_syncobj_destroy, handle);

    S(drm_syncobj_handle);
    O(drm_syncobj_handle, handle);
    O(drm_syncobj_handle, flags);
    O(drm_syncobj_handle, fd);
    O(drm_syncobj_handle, point);

    S(drm_syncobj_handle);
    O(drm_syncobj_handle, handle);
    O(drm_syncobj_handle, flags);
    O(drm_syncobj_handle, fd);
    O(drm_syncobj_handle, point);

    S(drm_syncobj_wait);
    O(drm_syncobj_wait, handles);
    O(drm_syncobj_wait, timeout_nsec);
    O(drm_syncobj_wait, count_handles);
    O(drm_syncobj_wait, flags);
    O(drm_syncobj_wait, first_signaled);

    S(drm_syncobj_timeline_wait);
    O(drm_syncobj_timeline_wait, handles);
    O(drm_syncobj_timeline_wait, points);
    O(drm_syncobj_timeline_wait, timeout_nsec);
    O(drm_syncobj_timeline_wait, count_handles);
    O(drm_syncobj_timeline_wait, flags);
    O(drm_syncobj_timeline_wait, first_signaled);

    S(drm_syncobj_array);
    O(drm_syncobj_array, handles);
    O(drm_syncobj_array, count_handles);

    S(drm_syncobj_timeline_array);
    O(drm_syncobj_timeline_array, handles);
    O(drm_syncobj_timeline_array, points);
    O(drm_syncobj_timeline_array, count_handles);

    S(drm_syncobj_timeline_array);
    O(drm_syncobj_timeline_array, handles);
    O(drm_syncobj_timeline_array, points);
    O(drm_syncobj_timeline_array, count_handles);

    S(drm_syncobj_transfer);
    O(drm_syncobj_transfer, src_handle);
    O(drm_syncobj_transfer, dst_handle);
    O(drm_syncobj_transfer, src_point);
    O(drm_syncobj_transfer, dst_point);

    S(drm_syncobj_eventfd);
    O(drm_syncobj_eventfd, handle);
    O(drm_syncobj_eventfd, flags);
    O(drm_syncobj_eventfd, point);
    O(drm_syncobj_eventfd, fd);

    S(drm_mode_atomic);
    O(drm_mode_atomic, flags);
    O(drm_mode_atomic, count_objs);
    O(drm_mode_atomic, objs_ptr);
    O(drm_mode_atomic, count_props_ptr);
    O(drm_mode_atomic, props_ptr);
    O(drm_mode_atomic, prop_values_ptr);

    C(DRM_CAP_SYNCOBJ);
    C(DRM_CAP_SYNCOBJ_TIMELINE);
    C(DRM_SYNCOBJ_CREATE_SIGNALED);
    C(DRM_SYNCOBJ_HANDLE_TO_FD_FLAGS_EXPORT_SYNC_FILE);
    C(DRM_SYNCOBJ_FD_TO_HANDLE_FLAGS_IMPORT_SYNC_FILE);
    C(DRM_SYNCOBJ_WAIT_FLAGS_WAIT_ALL);
    C(DRM_SYNCOBJ_WAIT_FLAGS_WAIT_FOR_SUBMIT);
    C(DRM_SYNCOBJ_WAIT_FLAGS_WAIT_AVAILABLE);
    C(DRM_CRTC_SEQUENCE_RELATIVE);
    return 0;
}
