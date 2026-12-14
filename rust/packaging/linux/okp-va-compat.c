#define _GNU_SOURCE
#include <dlfcn.h>
#include <stddef.h>
#include <stdint.h>

typedef void *VADisplay;
typedef unsigned int VABufferID;
typedef int VAStatus;

extern VAStatus vaMapBuffer(VADisplay dpy, VABufferID buf_id, void **pbuf);

typedef VAStatus (*vaMapBuffer2_fn)(VADisplay, VABufferID, void **, uint32_t);

/*
 * Private compatibility shim for bundled FFmpeg libavutil built against VA-API
 * 1.21+ headers when running on systems with VA-API 1.20 (such as Ubuntu 24.04,
 * whose libva.so.2 exports vaMapBuffer but not vaMapBuffer2; issue #1164).
 *
 * Delegates to host libva.so.2 vaMapBuffer2 via RTLD_NEXT when present, and
 * falls back to host vaMapBuffer otherwise.
 */
VAStatus vaMapBuffer2(VADisplay dpy, VABufferID buf_id, void **pbuf, uint32_t flags) {
    static vaMapBuffer2_fn cached = NULL;
    const vaMapBuffer2_fn sentinel = (vaMapBuffer2_fn)(uintptr_t)1;
    vaMapBuffer2_fn fn = __atomic_load_n(&cached, __ATOMIC_ACQUIRE);
    if (fn == NULL) {
        void *sym = dlsym(RTLD_NEXT, "vaMapBuffer2");
        fn = sym ? (vaMapBuffer2_fn)sym : sentinel;
        __atomic_store_n(&cached, fn, __ATOMIC_RELEASE);
    }
    if (fn != sentinel) {
        return fn(dpy, buf_id, pbuf, flags);
    }
    return vaMapBuffer(dpy, buf_id, pbuf);
}
