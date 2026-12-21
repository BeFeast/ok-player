#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <sys/mman.h>
#include <unistd.h>
#include <EGL/egl.h>
#include <GL/gl.h>
#include <math.h>
#include <stdbool.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <wayland-client.h>
#include <wayland-egl.h>

#include "viewporter-client-protocol.h"
#include "presentation-time-client-protocol.h"

#define OKP_FEEDBACK_RING_CAPACITY 1024

/* GTK diagnostics borrow the existing top-level surface. All these objects
 * stay on GTK's default event queue/main thread; no commit or display read is
 * performed here. Registry discovery is asynchronous and opt-in. */
#define GTK_TIMING_CAPACITY 64
struct okp_gtk_timing_record {
    uint64_t render_sequence;
    int64_t frame_counter;
    uint64_t observed_ns, presented_ns, output_sequence;
    uint32_t kind, clock_id, surface_id, refresh_ns, flags;
};
struct okp_gtk_timing;
struct gtk_timing_pending {
    struct okp_gtk_timing *owner;
    struct wp_presentation_feedback *feedback;
    struct okp_gtk_timing_record record;
};
struct okp_gtk_timing {
    struct wl_registry *registry;
    struct wp_presentation *presentation;
    struct wl_callback *discovery;
    struct wl_surface *surface; /* borrowed */
    uint32_t clock_id, global_name;
    bool discovered;
    int64_t last_counter;
    struct gtk_timing_pending *pending[GTK_TIMING_CAPACITY];
    struct okp_gtk_timing_record records[GTK_TIMING_CAPACITY];
    size_t read, write, lost;
};

static uint64_t monotonic_ns(void);

static void gtk_timing_push(struct okp_gtk_timing *owner,
                            struct okp_gtk_timing_record record) {
    size_t next = (owner->write + 1) % GTK_TIMING_CAPACITY;
    if (next == owner->read) { owner->lost++; return; }
    record.observed_ns = monotonic_ns();
    owner->records[owner->write] = record;
    owner->write = next;
}

static void gtk_timing_release(struct gtk_timing_pending *pending) {
    for (size_t i = 0; i < GTK_TIMING_CAPACITY; i++) {
        if (pending->owner->pending[i] == pending)
            pending->owner->pending[i] = NULL;
    }
    wp_presentation_feedback_destroy(pending->feedback);
    free(pending);
}

static void gtk_timing_output(void *data, struct wp_presentation_feedback *feedback,
                              struct wl_output *output) {
    (void)data; (void)feedback; (void)output;
}

static void gtk_timing_presented(void *data, struct wp_presentation_feedback *feedback,
    uint32_t hi, uint32_t lo, uint32_t ns, uint32_t refresh,
    uint32_t seq_hi, uint32_t seq_lo, uint32_t flags) {
    (void)feedback;
    struct gtk_timing_pending *pending = data;
    pending->record.kind = 1;
    pending->record.clock_id = pending->owner->clock_id;
    pending->record.presented_ns = (((uint64_t)hi << 32) | lo) * 1000000000ULL + ns;
    pending->record.output_sequence = ((uint64_t)seq_hi << 32) | seq_lo;
    pending->record.refresh_ns = refresh;
    pending->record.flags = flags;
    gtk_timing_push(pending->owner, pending->record);
    gtk_timing_release(pending);
}

static void gtk_timing_discarded(void *data, struct wp_presentation_feedback *feedback) {
    (void)feedback;
    struct gtk_timing_pending *pending = data;
    pending->record.kind = 2;
    pending->record.clock_id = pending->owner->clock_id;
    gtk_timing_push(pending->owner, pending->record);
    gtk_timing_release(pending);
}

static const struct wp_presentation_feedback_listener gtk_timing_listener = {
    gtk_timing_output, gtk_timing_presented, gtk_timing_discarded,
};

static void gtk_timing_clock(void *data, struct wp_presentation *presentation,
                             uint32_t clock_id) {
    (void)presentation;
    struct okp_gtk_timing *owner = data;
    owner->clock_id = clock_id;
    gtk_timing_push(owner, (struct okp_gtk_timing_record){.kind = 3, .clock_id = clock_id});
}
static const struct wp_presentation_listener gtk_timing_clock_listener = {gtk_timing_clock};

static void gtk_timing_global(void *data, struct wl_registry *registry,
                              uint32_t name, const char *interface, uint32_t version) {
    struct okp_gtk_timing *owner = data;
    if (!owner->presentation && version >= 1 && !strcmp(interface, "wp_presentation")) {
        owner->presentation = wl_registry_bind(registry, name, &wp_presentation_interface, 1);
        owner->global_name = name;
        wp_presentation_add_listener(owner->presentation, &gtk_timing_clock_listener, owner);
    }
}
static void gtk_timing_removed(void *data, struct wl_registry *registry, uint32_t name) {
    (void)registry;
    struct okp_gtk_timing *owner = data;
    if (owner->presentation && name == owner->global_name) {
        wp_presentation_destroy(owner->presentation);
        owner->presentation = NULL;
        gtk_timing_push(owner, (struct okp_gtk_timing_record){.kind = 4});
    }
}
static const struct wl_registry_listener gtk_timing_registry_listener = {
    gtk_timing_global, gtk_timing_removed,
};
static void gtk_timing_discovered(void *data, struct wl_callback *callback, uint32_t serial) {
    (void)serial;
    struct okp_gtk_timing *owner = data;
    owner->discovered = true;
    owner->discovery = NULL;
    wl_callback_destroy(callback);
    if (!owner->presentation)
        gtk_timing_push(owner, (struct okp_gtk_timing_record){.kind = 4});
}
static const struct wl_callback_listener gtk_timing_sync_listener = {gtk_timing_discovered};

struct okp_gtk_timing *okp_gtk_timing_create(struct wl_display *display,
                                           struct wl_surface *surface) {
    if (!display || !surface || !getenv("OKP_PRESENT_LOG")) return NULL;
    struct okp_gtk_timing *owner = calloc(1, sizeof(*owner));
    if (!owner) return NULL;
    owner->surface = surface;
    owner->clock_id = UINT32_MAX;
    owner->last_counter = -1;
    owner->registry = wl_display_get_registry(display);
    wl_registry_add_listener(owner->registry, &gtk_timing_registry_listener, owner);
    owner->discovery = wl_display_sync(display);
    wl_callback_add_listener(owner->discovery, &gtk_timing_sync_listener, owner);
    return owner;
}

/* 1=requested, 0=discovery pending, 2=duplicate frame, 3=capacity,
 * 4=unsupported. Feedback is attached to GTK's next commit, never our own. */
int okp_gtk_timing_request(struct okp_gtk_timing *owner, uint64_t sequence, int64_t counter) {
    if (!owner) return 4;
    if (!owner->presentation) return owner->discovered ? 4 : 0;
    if (owner->last_counter == counter) return 2;
    size_t slot = 0;
    while (slot < GTK_TIMING_CAPACITY && owner->pending[slot]) slot++;
    if (slot == GTK_TIMING_CAPACITY) return 3;
    struct gtk_timing_pending *pending = calloc(1, sizeof(*pending));
    if (!pending) return 3;
    pending->owner = owner;
    pending->record.render_sequence = sequence;
    pending->record.frame_counter = counter;
    pending->record.surface_id = wl_proxy_get_id((struct wl_proxy *)owner->surface);
    pending->feedback = wp_presentation_feedback(owner->presentation, owner->surface);
    if (!pending->feedback) { free(pending); return 3; }
    owner->pending[slot] = pending;
    owner->last_counter = counter;
    wp_presentation_feedback_add_listener(pending->feedback, &gtk_timing_listener, pending);
    return 1;
}

bool okp_gtk_timing_take(struct okp_gtk_timing *owner, struct okp_gtk_timing_record *record) {
    if (owner->read == owner->write) {
        if (!owner->lost) return false;
        *record = (struct okp_gtk_timing_record){.kind = 5, .output_sequence = owner->lost};
        owner->lost = 0;
        return true;
    }
    *record = owner->records[owner->read];
    owner->read = (owner->read + 1) % GTK_TIMING_CAPACITY;
    return true;
}

uint32_t okp_gtk_timing_destroy(struct okp_gtk_timing *owner) {
    if (!owner) return 0;
    uint32_t cancelled = 0;
    for (size_t i = 0; i < GTK_TIMING_CAPACITY; i++) {
        if (owner->pending[i]) { gtk_timing_release(owner->pending[i]); cancelled++; }
    }
    if (owner->discovery) wl_callback_destroy(owner->discovery);
    if (owner->presentation) wp_presentation_destroy(owner->presentation);
    wl_registry_destroy(owner->registry);
    free(owner);
    return cancelled;
}

enum okp_wayland_feedback_kind {
    OKP_WAYLAND_FEEDBACK_PRESENTED = 1,
    OKP_WAYLAND_FEEDBACK_DISCARDED = 2,
};

struct okp_wayland_feedback_record {
    uint32_t kind;
    uint64_t observed_monotonic_ns;
    uint64_t presented_ns;
    uint64_t sequence;
    uint32_t refresh_ns;
    uint32_t flags;
    int32_t width;
    int32_t height;
};

struct pending_feedback;

#ifndef EGL_CONTEXT_MAJOR_VERSION
#define EGL_CONTEXT_MAJOR_VERSION 0x3098
#endif
#ifndef EGL_CONTEXT_MINOR_VERSION
#define EGL_CONTEXT_MINOR_VERSION 0x30FB
#endif
#ifndef EGL_CONTEXT_OPENGL_PROFILE_MASK
#define EGL_CONTEXT_OPENGL_PROFILE_MASK 0x30FD
#endif
#ifndef EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT
#define EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT 0x00000001
#endif

struct okp_wayland_video_plane {
    struct wl_display *display;
    struct wl_compositor *compositor;
    struct wl_event_queue *queue;
    struct wl_registry *registry;
    struct wl_subcompositor *subcompositor;
    struct wl_shm *shm;
    struct wl_surface *content;
    struct wl_subsurface *content_subsurface;
    struct wp_viewporter *viewporter;
    struct wp_presentation *presentation;
    struct wl_surface *surface;
    struct wl_subsurface *subsurface;
    struct wp_viewport *viewport;
    struct wl_egl_window *egl_window;
    EGLDisplay egl_display;
    EGLContext egl_context;
    EGLSurface egl_surface;
    int logical_width;
    int logical_height;
    int buffer_width;
    int buffer_height;
    /* Corner radius of the rounded shell above this plane, logical px.
     * Written from the GTK thread, applied on the render thread at swap:
     * the corner arcs are cleared to transparent alpha so the square plane
     * no longer pokes through the shell's rounded corners (#778). */
    atomic_int corner_radius;
    int applied_region_radius;
    struct pending_feedback *pending_feedback;
    struct okp_wayland_feedback_record feedback_ring[OKP_FEEDBACK_RING_CAPACITY];
    atomic_size_t feedback_read;
    atomic_size_t feedback_write;
};

struct pending_feedback {
    struct okp_wayland_video_plane *plane;
    struct wp_presentation_feedback *feedback;
    struct pending_feedback *next;
};

static void write_error(char *buffer, size_t length, const char *message) {
    if (buffer == NULL || length == 0) {
        return;
    }
    snprintf(buffer, length, "%s", message);
}

static void write_egl_error(char *buffer, size_t length, const char *operation) {
    if (buffer == NULL || length == 0) {
        return;
    }
    snprintf(buffer, length, "%s failed with EGL error 0x%04x", operation,
             (unsigned int)eglGetError());
}

static EGLContext create_mpv_style_context(EGLDisplay display, EGLConfig config) {
    static const EGLint versions[][3] = {
        {4, 4, EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT},
        {3, 2, EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT},
        {2, 1, 0},
    };
    for (size_t index = 0; index < sizeof(versions) / sizeof(versions[0]); index++) {
        EGLint attributes[] = {
            EGL_CONTEXT_MAJOR_VERSION, versions[index][0],
            EGL_CONTEXT_MINOR_VERSION, versions[index][1],
            EGL_CONTEXT_OPENGL_PROFILE_MASK, versions[index][2],
            EGL_NONE,
        };
        EGLContext context =
            eglCreateContext(display, config, EGL_NO_CONTEXT, attributes);
        if (context != EGL_NO_CONTEXT) {
            return context;
        }
    }
    return eglCreateContext(display, config, EGL_NO_CONTEXT,
                            (EGLint[]){EGL_NONE});
}

static void registry_global(void *data, struct wl_registry *registry, uint32_t name,
                            const char *interface, uint32_t version) {
    struct okp_wayland_video_plane *state = data;
    if (strcmp(interface, wl_shm_interface.name) == 0) {
        state->shm = wl_registry_bind(registry, name, &wl_shm_interface, 1);
        return;
    }
    if (strcmp(interface, wl_subcompositor_interface.name) == 0) {
        state->subcompositor = wl_registry_bind(
            registry, name, &wl_subcompositor_interface, version < 1 ? version : 1);
    } else if (strcmp(interface, wp_viewporter_interface.name) == 0) {
        state->viewporter = wl_registry_bind(
            registry, name, &wp_viewporter_interface, version < 1 ? version : 1);
    } else if (strcmp(interface, wp_presentation_interface.name) == 0) {
        state->presentation = wl_registry_bind(
            registry, name, &wp_presentation_interface, version < 1 ? version : 1);
    }
}

static void registry_global_remove(void *data, struct wl_registry *registry, uint32_t name) {
    (void)data;
    (void)registry;
    (void)name;
}

static const struct wl_registry_listener registry_listener = {
    .global = registry_global,
    .global_remove = registry_global_remove,
};

static bool bind_wayland_globals(
    struct okp_wayland_video_plane *plane, char *error, size_t error_length) {
    struct wl_proxy *display_wrapper = wl_proxy_create_wrapper(plane->display);
    if (display_wrapper == NULL) {
        write_error(error, error_length, "wl_proxy_create_wrapper failed");
        return false;
    }

    plane->queue = wl_display_create_queue(plane->display);
    if (plane->queue == NULL) {
        wl_proxy_wrapper_destroy(display_wrapper);
        write_error(error, error_length, "wl_display_create_queue failed");
        return false;
    }
    wl_proxy_set_queue(display_wrapper, plane->queue);
    plane->registry = wl_display_get_registry((struct wl_display *)display_wrapper);
    wl_proxy_wrapper_destroy(display_wrapper);
    if (plane->registry == NULL) {
        write_error(error, error_length, "wl_display_get_registry failed");
        return false;
    }
    wl_registry_add_listener(plane->registry, &registry_listener, plane);
    if (wl_display_roundtrip_queue(plane->display, plane->queue) < 0) {
        write_error(error, error_length, "Wayland registry roundtrip failed");
        return false;
    }
    if (plane->subcompositor == NULL) {
        write_error(error, error_length, "the Wayland compositor has no wl_subcompositor");
        return false;
    }
    if (plane->viewporter == NULL) {
        write_error(error, error_length, "the Wayland compositor has no wp_viewporter");
        return false;
    }
    return true;
}

/* mpv embeds its DMA-BUF tree at (0,0) of the supplied parent. Give it
 * a mapped, input-transparent pixel at the GTK content origin. Keep EGL
 * as a sibling directly below it so its swaps stay independent of mpv. */
static bool create_content_origin(struct okp_wayland_video_plane *plane,
                                  struct wl_surface *parent) {
    if (!plane->shm) return false;
    plane->content = wl_compositor_create_surface(plane->compositor);
    if (!plane->content) return false;
    plane->content_subsurface = wl_subcompositor_get_subsurface(
        plane->subcompositor, plane->content, parent);
    if (!plane->content_subsurface) return false;
    wl_subsurface_place_below(plane->content_subsurface, parent);
    wl_subsurface_set_desync(plane->content_subsurface);

    struct wl_region *empty = wl_compositor_create_region(plane->compositor);
    if (!empty) return false;
    wl_surface_set_input_region(plane->content, empty);
    wl_region_destroy(empty);

    /* A freshly extended file is zero-filled (transparent ARGB). The
     * compositor retains the storage after the client releases its handles. */
    int fd = memfd_create("okp-video-origin", MFD_CLOEXEC);
    if (fd < 0) return false;
    struct wl_shm_pool *pool = ftruncate(fd, 4) == 0
        ? wl_shm_create_pool(plane->shm, fd, 4) : NULL;
    close(fd);
    if (!pool) return false;
    struct wl_buffer *pixel = wl_shm_pool_create_buffer(
        pool, 0, 1, 1, 4, WL_SHM_FORMAT_ARGB8888);
    wl_shm_pool_destroy(pool);
    if (!pixel) return false;
    wl_surface_attach(plane->content, pixel, 0, 0);
    wl_surface_damage(plane->content, 0, 0, 1, 1);
    wl_surface_commit(plane->content);
    wl_buffer_destroy(pixel);
    return true;
}

struct wl_surface *okp_wayland_video_parent(struct okp_wayland_video_plane *plane) {
    return plane->content;
}

/* GTK thread only. The pending position is applied atomically with the
 * next GTK parent commit, including on entry to and exit from fullscreen. */
void okp_wayland_video_position(struct okp_wayland_video_plane *plane, int x, int y) {
    wl_subsurface_set_position(plane->subsurface, x, y);
    wl_subsurface_set_position(plane->content_subsurface, x, y);
    /* Apply mpv's placement and stacking requests on its parent. */
    wl_surface_commit(plane->content);
}

/* GTK thread only. mpv's DMA-BUF output adds its subsurface to `content`
 * when its video output starts, and adding a subsurface is double-buffered
 * on the parent: it is not shown until `content` commits again. The only
 * other commits of `content` follow GTK surface layout, which is usually
 * over by the time a cold launch's VO starts, so that launch kept a mapped
 * window with no video (#771). Commit after every VO (re)configuration. */
void okp_wayland_video_commit_parent(struct okp_wayland_video_plane *plane) {
    wl_surface_commit(plane->content);
    wl_display_flush(plane->display);
}

static void remove_pending_feedback(struct pending_feedback *pending) {
    struct pending_feedback **cursor = &pending->plane->pending_feedback;
    while (*cursor != NULL) {
        if (*cursor == pending) {
            *cursor = pending->next;
            return;
        }
        cursor = &(*cursor)->next;
    }
}

static void push_feedback(
    struct okp_wayland_video_plane *plane,
    struct okp_wayland_feedback_record record) {
    size_t write = atomic_load_explicit(&plane->feedback_write, memory_order_relaxed);
    size_t next = (write + 1) % OKP_FEEDBACK_RING_CAPACITY;
    size_t read = atomic_load_explicit(&plane->feedback_read, memory_order_acquire);
    if (next == read) {
        return;
    }
    plane->feedback_ring[write] = record;
    atomic_store_explicit(&plane->feedback_write, next, memory_order_release);
}

static uint64_t monotonic_ns(void) {
    struct timespec timestamp = {0};
    if (clock_gettime(CLOCK_MONOTONIC, &timestamp) != 0) {
        return 0;
    }
    return (uint64_t)timestamp.tv_sec * 1000000000ULL +
           (uint64_t)timestamp.tv_nsec;
}

static void feedback_sync_output(
    void *data, struct wp_presentation_feedback *feedback, struct wl_output *output) {
    (void)data;
    (void)feedback;
    (void)output;
}

static void feedback_presented(
    void *data, struct wp_presentation_feedback *feedback, uint32_t tv_sec_hi,
    uint32_t tv_sec_lo, uint32_t tv_nsec, uint32_t refresh_nsec,
    uint32_t seq_hi, uint32_t seq_lo, uint32_t flags) {
    struct pending_feedback *pending = data;
    struct okp_wayland_video_plane *plane = pending->plane;
    uint64_t seconds = ((uint64_t)tv_sec_hi << 32) | tv_sec_lo;
    push_feedback(plane, (struct okp_wayland_feedback_record) {
        .kind = OKP_WAYLAND_FEEDBACK_PRESENTED,
        .observed_monotonic_ns = monotonic_ns(),
        .presented_ns = seconds * 1000000000ULL + tv_nsec,
        .sequence = ((uint64_t)seq_hi << 32) | seq_lo,
        .refresh_ns = refresh_nsec,
        .flags = flags,
        .width = plane->buffer_width,
        .height = plane->buffer_height,
    });
    remove_pending_feedback(pending);
    wp_presentation_feedback_destroy(feedback);
    free(pending);
}

static void feedback_discarded(
    void *data, struct wp_presentation_feedback *feedback) {
    struct pending_feedback *pending = data;
    push_feedback(pending->plane, (struct okp_wayland_feedback_record) {
        .kind = OKP_WAYLAND_FEEDBACK_DISCARDED,
        .observed_monotonic_ns = monotonic_ns(),
    });
    remove_pending_feedback(pending);
    wp_presentation_feedback_destroy(feedback);
    free(pending);
}

static const struct wp_presentation_feedback_listener feedback_listener = {
    .sync_output = feedback_sync_output,
    .presented = feedback_presented,
    .discarded = feedback_discarded,
};

static void request_presentation_feedback(struct okp_wayland_video_plane *plane) {
    if (plane->presentation == NULL || getenv("OKP_PRESENT_LOG") == NULL) {
        return;
    }
    struct pending_feedback *pending = calloc(1, sizeof(*pending));
    if (pending == NULL) {
        return;
    }
    pending->plane = plane;
    pending->feedback = wp_presentation_feedback(plane->presentation, plane->surface);
    if (pending->feedback == NULL) {
        free(pending);
        return;
    }
    wl_proxy_set_queue((struct wl_proxy *)pending->feedback, plane->queue);
    pending->next = plane->pending_feedback;
    plane->pending_feedback = pending;
    wp_presentation_feedback_add_listener(
        pending->feedback, &feedback_listener, pending);
}

static void set_regions(struct okp_wayland_video_plane *plane) {
    struct wl_region *input = wl_compositor_create_region(plane->compositor);
    if (input != NULL) {
        wl_surface_set_input_region(plane->surface, input);
        wl_region_destroy(input);
    }

    struct wl_region *opaque = wl_compositor_create_region(plane->compositor);
    if (opaque != NULL) {
        int radius = atomic_load_explicit(&plane->corner_radius, memory_order_acquire);
        if (radius > 0 && plane->logical_width > 2 * radius &&
            plane->logical_height > 2 * radius) {
            /* Leave the corner squares out of the opaque region: their
             * pixels carry the transparent arc alpha. */
            wl_region_add(opaque, 0, radius, plane->logical_width,
                          plane->logical_height - 2 * radius);
            wl_region_add(opaque, radius, 0, plane->logical_width - 2 * radius,
                          plane->logical_height);
        } else {
            wl_region_add(opaque, 0, 0, plane->logical_width, plane->logical_height);
        }
        wl_surface_set_opaque_region(plane->surface, opaque);
        wl_region_destroy(opaque);
        plane->applied_region_radius = radius;
    }
}

static void destroy_plane(struct okp_wayland_video_plane *plane) {
    if (plane == NULL) {
        return;
    }
    if (plane->egl_display != EGL_NO_DISPLAY) {
        eglMakeCurrent(plane->egl_display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
        if (plane->egl_surface != EGL_NO_SURFACE) {
            eglDestroySurface(plane->egl_display, plane->egl_surface);
        }
        if (plane->egl_context != EGL_NO_CONTEXT) {
            eglDestroyContext(plane->egl_display, plane->egl_context);
        }
    }
    if (plane->egl_window != NULL) {
        wl_egl_window_destroy(plane->egl_window);
    }
    if (plane->viewport != NULL) {
        wp_viewport_destroy(plane->viewport);
    }
    if (plane->subsurface != NULL) {
        wl_subsurface_destroy(plane->subsurface);
    }
    if (plane->surface != NULL) {
        wl_surface_destroy(plane->surface);
    }
    if (plane->content_subsurface) wl_subsurface_destroy(plane->content_subsurface);
    if (plane->content) wl_surface_destroy(plane->content);
    if (plane->shm) wl_shm_destroy(plane->shm);
    if (plane->subcompositor != NULL) {
        wl_subcompositor_destroy(plane->subcompositor);
    }
    if (plane->viewporter != NULL) {
        wp_viewporter_destroy(plane->viewporter);
    }
    while (plane->pending_feedback != NULL) {
        struct pending_feedback *pending = plane->pending_feedback;
        plane->pending_feedback = pending->next;
        wp_presentation_feedback_destroy(pending->feedback);
        free(pending);
    }
    if (plane->presentation != NULL) {
        wp_presentation_destroy(plane->presentation);
    }
    if (plane->registry != NULL) {
        wl_registry_destroy(plane->registry);
    }
    if (plane->queue != NULL) {
        wl_event_queue_destroy(plane->queue);
    }
    free(plane);
}

struct okp_wayland_video_plane *okp_wayland_video_plane_create(
    void *display_pointer, void *compositor_pointer, void *parent_surface_pointer,
    void *egl_display_pointer, int logical_width, int logical_height,
    int buffer_width, int buffer_height, char *error, size_t error_length) {
    if (display_pointer == NULL || compositor_pointer == NULL ||
        parent_surface_pointer == NULL || egl_display_pointer == NULL) {
        write_error(error, error_length, "GDK did not expose the required Wayland/EGL handles");
        return NULL;
    }

    struct okp_wayland_video_plane *plane = calloc(1, sizeof(*plane));
    if (plane == NULL) {
        write_error(error, error_length, "allocating the native video plane failed");
        return NULL;
    }
    plane->display = display_pointer;
    plane->compositor = compositor_pointer;
    plane->egl_display = (EGLDisplay)egl_display_pointer;
    plane->egl_context = EGL_NO_CONTEXT;
    plane->egl_surface = EGL_NO_SURFACE;
    plane->logical_width = logical_width > 0 ? logical_width : 1;
    plane->logical_height = logical_height > 0 ? logical_height : 1;
    plane->buffer_width = buffer_width > 0 ? buffer_width : 1;
    plane->buffer_height = buffer_height > 0 ? buffer_height : 1;
    atomic_init(&plane->feedback_read, 0);
    atomic_init(&plane->feedback_write, 0);
    atomic_init(&plane->corner_radius, 0);

    if (!bind_wayland_globals(plane, error, error_length)) {
        destroy_plane(plane);
        return NULL;
    }
    if (!create_content_origin(plane, parent_surface_pointer)) {
        write_error(error, error_length, "could not create Wayland video parent");
        destroy_plane(plane);
        return NULL;
    }
    plane->surface = wl_compositor_create_surface(plane->compositor);
    if (plane->surface == NULL) {
        write_error(error, error_length, "wl_compositor_create_surface failed");
        destroy_plane(plane);
        return NULL;
    }
    plane->viewport = wp_viewporter_get_viewport(plane->viewporter, plane->surface);
    if (plane->viewport == NULL) {
        write_error(error, error_length, "wp_viewporter_get_viewport failed");
        destroy_plane(plane);
        return NULL;
    }
    plane->subsurface = wl_subcompositor_get_subsurface(
        plane->subcompositor, plane->surface, parent_surface_pointer);
    if (plane->subsurface == NULL) {
        write_error(error, error_length, "wl_subcompositor_get_subsurface failed");
        destroy_plane(plane);
        return NULL;
    }
    wl_subsurface_place_below(plane->subsurface, plane->content);
    // The video plane must commit independently of GTK's GSK/frame-clock path.
    wl_subsurface_set_desync(plane->subsurface);
    // A viewport lets the subsurface use GTK's exact fractional scale instead
    // of rounding 150% or 175% up to the integer buffer scale.
    wl_surface_set_buffer_scale(plane->surface, 1);
    wp_viewport_set_destination(
        plane->viewport, plane->logical_width, plane->logical_height);
    set_regions(plane);

    EGLint config_attributes[] = {
        EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
        EGL_RENDERABLE_TYPE, EGL_OPENGL_BIT,
        EGL_RED_SIZE, 8,
        EGL_GREEN_SIZE, 8,
        EGL_BLUE_SIZE, 8,
        EGL_ALPHA_SIZE, 8,
        EGL_NONE,
    };
    EGLConfig config = NULL;
    EGLint config_count = 0;
    if (!eglBindAPI(EGL_OPENGL_API)) {
        write_egl_error(error, error_length, "eglBindAPI");
        destroy_plane(plane);
        return NULL;
    }
    if (!eglChooseConfig(plane->egl_display, config_attributes, &config, 1,
                         &config_count) || config_count < 1) {
        write_egl_error(error, error_length, "eglChooseConfig");
        destroy_plane(plane);
        return NULL;
    }
    plane->egl_context = create_mpv_style_context(plane->egl_display, config);
    if (plane->egl_context == EGL_NO_CONTEXT) {
        write_egl_error(error, error_length, "eglCreateContext");
        destroy_plane(plane);
        return NULL;
    }

    plane->egl_window = wl_egl_window_create(
        plane->surface, plane->buffer_width, plane->buffer_height);
    if (plane->egl_window == NULL) {
        write_error(error, error_length, "wl_egl_window_create failed");
        destroy_plane(plane);
        return NULL;
    }
    plane->egl_surface = eglCreateWindowSurface(
        plane->egl_display, config, (EGLNativeWindowType)plane->egl_window, NULL);
    if (plane->egl_surface == EGL_NO_SURFACE) {
        write_egl_error(error, error_length, "eglCreateWindowSurface");
        destroy_plane(plane);
        return NULL;
    }
    if (!eglMakeCurrent(plane->egl_display, plane->egl_surface, plane->egl_surface,
                        plane->egl_context)) {
        write_egl_error(error, error_length, "eglMakeCurrent");
        destroy_plane(plane);
        return NULL;
    }
    if (getenv("OKP_DEBUG_WINDOW_FIT") != NULL) {
        fprintf(stderr, "native GL context: version=%s vendor=%s renderer=%s\n",
                (const char *)glGetString(GL_VERSION),
                (const char *)glGetString(GL_VENDOR),
                (const char *)glGetString(GL_RENDERER));
    }
    /* Match mpv's native Wayland OpenGL context. Blocking EGL presentation
     * misses the next vblank once a 4K render consumes part of the frame
     * budget; mpv uses interval 0 and performs Wayland frame pacing outside
     * EGL instead. libmpv's update callback provides the first-stage pacing
     * for this embedded surface. */
    if (!eglSwapInterval(plane->egl_display, 0)) {
        write_egl_error(error, error_length, "eglSwapInterval");
        destroy_plane(plane);
        return NULL;
    }

    glViewport(0, 0, plane->buffer_width, plane->buffer_height);
    glClearColor(0.0f, 0.0f, 0.0f, 1.0f);
    glClear(GL_COLOR_BUFFER_BIT);
    if (!eglSwapBuffers(plane->egl_display, plane->egl_surface)) {
        write_egl_error(error, error_length, "initial eglSwapBuffers");
        destroy_plane(plane);
        return NULL;
    }
    wl_display_flush(plane->display);
    return plane;
}

void okp_wayland_video_plane_destroy(struct okp_wayland_video_plane *plane) {
    destroy_plane(plane);
}

bool okp_wayland_video_plane_make_current(struct okp_wayland_video_plane *plane) {
    return plane != NULL &&
           eglMakeCurrent(plane->egl_display, plane->egl_surface, plane->egl_surface,
                          plane->egl_context);
}

bool okp_wayland_video_plane_release_current(struct okp_wayland_video_plane *plane) {
    return plane != NULL &&
           eglMakeCurrent(plane->egl_display, EGL_NO_SURFACE, EGL_NO_SURFACE,
                          EGL_NO_CONTEXT);
}

/* Clear the four corner arcs of the freshly rendered buffer to transparent
 * so the compositor shows the desktop there, matching the rounded chrome the
 * GTK parent surface draws above this plane. Runs on the render thread with
 * the EGL context current, immediately before the swap that commits the
 * buffer (#778). */
static void apply_corner_mask(struct okp_wayland_video_plane *plane) {
    int radius = atomic_load_explicit(&plane->corner_radius, memory_order_acquire);
    if (radius != plane->applied_region_radius) {
        set_regions(plane);
    }
    if (radius <= 0) {
        return;
    }
    double scale_x = (double)plane->buffer_width / (double)plane->logical_width;
    double scale_y = (double)plane->buffer_height / (double)plane->logical_height;
    int rx = (int)ceil((double)radius * scale_x);
    int ry = (int)ceil((double)radius * scale_y);
    if (rx <= 0 || ry <= 0 || plane->buffer_width <= 2 * rx ||
        plane->buffer_height <= 2 * ry) {
        return;
    }
    /* The renderer wrote arbitrary alpha; the compositor honours it outside
     * the opaque region, so pin the whole buffer opaque first. */
    glColorMask(GL_FALSE, GL_FALSE, GL_FALSE, GL_TRUE);
    glClearColor(0.0f, 0.0f, 0.0f, 1.0f);
    glClear(GL_COLOR_BUFFER_BIT);
    glColorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
    glEnable(GL_SCISSOR_TEST);
    glClearColor(0.0f, 0.0f, 0.0f, 0.0f);
    for (int row = 0; row < ry; row++) {
        double reach = 1.0 - (((double)row + 0.5) / (double)ry);
        double cut = (double)rx * (1.0 - sqrt(fmax(0.0, 1.0 - reach * reach)));
        int columns = (int)ceil(cut);
        if (columns <= 0) {
            continue;
        }
        int top = plane->buffer_height - 1 - row;
        int right = plane->buffer_width - columns;
        glScissor(0, row, columns, 1);
        glClear(GL_COLOR_BUFFER_BIT);
        glScissor(right, row, columns, 1);
        glClear(GL_COLOR_BUFFER_BIT);
        glScissor(0, top, columns, 1);
        glClear(GL_COLOR_BUFFER_BIT);
        glScissor(right, top, columns, 1);
        glClear(GL_COLOR_BUFFER_BIT);
    }
    glDisable(GL_SCISSOR_TEST);
}

void okp_wayland_video_plane_set_corner_radius(
    struct okp_wayland_video_plane *plane, int radius) {
    if (plane == NULL) {
        return;
    }
    atomic_store_explicit(&plane->corner_radius, radius > 0 ? radius : 0,
                          memory_order_release);
}

bool okp_wayland_video_plane_swap(struct okp_wayland_video_plane *plane) {
    if (plane == NULL) {
        return false;
    }
    apply_corner_mask(plane);
    request_presentation_feedback(plane);
    bool swapped = eglSwapBuffers(plane->egl_display, plane->egl_surface);
    wl_display_dispatch_queue_pending(plane->display, plane->queue);
    return swapped;
}

bool okp_wayland_video_plane_take_feedback(
    struct okp_wayland_video_plane *plane,
    struct okp_wayland_feedback_record *record) {
    if (plane == NULL || record == NULL) {
        return false;
    }
    size_t read = atomic_load_explicit(&plane->feedback_read, memory_order_relaxed);
    size_t write = atomic_load_explicit(&plane->feedback_write, memory_order_acquire);
    if (read == write) {
        return false;
    }
    *record = plane->feedback_ring[read];
    atomic_store_explicit(
        &plane->feedback_read,
        (read + 1) % OKP_FEEDBACK_RING_CAPACITY,
        memory_order_release);
    return true;
}

void okp_wayland_video_plane_resize(struct okp_wayland_video_plane *plane, int width,
                                    int height, int buffer_width, int buffer_height) {
    if (plane == NULL) {
        return;
    }
    plane->logical_width = width > 0 ? width : 1;
    plane->logical_height = height > 0 ? height : 1;
    plane->buffer_width = buffer_width > 0 ? buffer_width : 1;
    plane->buffer_height = buffer_height > 0 ? buffer_height : 1;
    wp_viewport_set_destination(
        plane->viewport, plane->logical_width, plane->logical_height);
    wl_egl_window_resize(
        plane->egl_window, plane->buffer_width, plane->buffer_height, 0, 0);
    set_regions(plane);
    if (getenv("OKP_DEBUG_WINDOW_FIT") != NULL) {
        fprintf(stderr,
                "native video geometry applied: surface=%dx%d+0,0 "
                "subsurface=%dx%d+0,0 buffer=%dx%d\n",
                plane->logical_width, plane->logical_height,
                plane->logical_width, plane->logical_height,
                plane->buffer_width, plane->buffer_height);
    }
}
