// The headless launch smoke uses this preload in its negative control. GTK's
// frame clock is queried from the UI thread while it paints the video widget.
#define _POSIX_C_SOURCE 200809L
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

int64_t gdk_frame_clock_get_frame_counter(void *clock) {
    typedef int64_t (*get_frame_counter)(void *);
    static get_frame_counter real_get_frame_counter;
    static int blocked;

    if (real_get_frame_counter == NULL) {
        real_get_frame_counter = (get_frame_counter)dlsym(RTLD_NEXT, "gdk_frame_clock_get_frame_counter");
        if (real_get_frame_counter == NULL) {
            abort();
        }
    }

    const char *marker = getenv("OKP_SMOKE_BLOCK_ARM");
    if (!blocked && marker != NULL && access(marker, F_OK) == 0) {
        blocked = 1;
        fputs("negative control: blocking the GTK frame clock\n", stderr);
        const struct timespec delay = {.tv_sec = 2, .tv_nsec = 0};
        nanosleep(&delay, NULL);
    }

    return real_get_frame_counter(clock);
}
