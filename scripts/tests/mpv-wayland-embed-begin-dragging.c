#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#include "config.h"
#include "input/input.h"
#include "input/keycodes.h"
#include "video/out/vo.h"
#include "video/out/wayland_common.h"
#include "xdg-shell.h"

static int toplevel_move_calls;
static struct xdg_toplevel *last_move_toplevel;
static struct wl_seat *last_move_seat;
static uint32_t last_move_serial;

static int test_dragging_calls;
static bool test_dragging_result;

static int put_key_calls;
static int last_put_key;

static void test_xdg_toplevel_move(struct xdg_toplevel *xdg_toplevel,
                                   struct wl_seat *seat, uint32_t serial)
{
    if (!xdg_toplevel) {
        fprintf(stderr, "FAIL: xdg_toplevel_move called with NULL xdg_toplevel\n");
        exit(1);
    }
    toplevel_move_calls++;
    last_move_toplevel = xdg_toplevel;
    last_move_seat = seat;
    last_move_serial = serial;
}

static bool test_mp_input_test_dragging(struct input_ctx *ictx, int x, int y)
{
    (void)ictx;
    (void)x;
    (void)y;
    test_dragging_calls++;
    return test_dragging_result;
}

static void test_mp_input_put_key(struct input_ctx *ictx, int code)
{
    (void)ictx;
    put_key_calls++;
    last_put_key = code;
}

#define xdg_toplevel_move test_xdg_toplevel_move
#define mp_input_test_dragging test_mp_input_test_dragging
#define mp_input_put_key test_mp_input_put_key

// Compile the pinned tree's implementation into this test translation unit.
// The macros above intercept only the xdg-shell move request and input queries;
// begin_dragging itself is the production function under test.
#include "video/out/wayland_common.c"

static void fail(const char *message)
{
    fprintf(stderr, "FAIL: %s\n", message);
    exit(1);
}

static void require(bool condition, const char *message)
{
    if (!condition)
        fail(message);
}

static void reset_counters(void)
{
    toplevel_move_calls = 0;
    last_move_toplevel = NULL;
    last_move_seat = NULL;
    last_move_serial = 0;
    test_dragging_calls = 0;
    test_dragging_result = false;
    put_key_calls = 0;
    last_put_key = 0;
}

static void test_embedded_null_toplevel_is_noop(void)
{
    reset_counters();
    struct vo vo = {0};
    struct vo_wayland_seat seat = {
        .seat = (struct wl_seat *)(uintptr_t)0x5678,
        .pointer_button_serial = 42,
    };
    struct vo_wayland_state wl = {
        .vo = &vo,
        .embedded = true,
        .xdg_toplevel = NULL,
        .last_button_seat = &seat,
        .locked_size = false,
    };

    begin_dragging(&wl);

    require(toplevel_move_calls == 0,
            "embedded begin_dragging must not call xdg_toplevel_move");
    require(test_dragging_calls == 0,
            "embedded begin_dragging should return before testing dragging");
    require(put_key_calls == 0,
            "embedded begin_dragging must not emit MP_INPUT_RELEASE_ALL");
    require(wl.last_button_seat == &seat,
            "embedded begin_dragging must not mutate last_button_seat");
}

static void test_standalone_null_toplevel_is_noop(void)
{
    reset_counters();
    struct vo vo = {0};
    struct vo_wayland_seat seat = {
        .seat = (struct wl_seat *)(uintptr_t)0x5678,
        .pointer_button_serial = 77,
    };
    struct vo_wayland_state wl = {
        .vo = &vo,
        .embedded = false,
        .xdg_toplevel = NULL,
        .last_button_seat = &seat,
        .locked_size = false,
    };

    begin_dragging(&wl);

    require(toplevel_move_calls == 0,
            "NULL xdg_toplevel must not reach xdg_toplevel_move");
    require(put_key_calls == 0,
            "NULL xdg_toplevel must not emit MP_INPUT_RELEASE_ALL");
    require(wl.last_button_seat == &seat,
            "NULL xdg_toplevel must not mutate last_button_seat");
}

static void test_embedded_non_null_toplevel_is_still_noop(void)
{
    reset_counters();
    struct vo vo = {0};
    struct vo_wayland_seat seat = {
        .seat = (struct wl_seat *)(uintptr_t)0x5678,
        .pointer_button_serial = 99,
    };
    struct vo_wayland_state wl = {
        .vo = &vo,
        .embedded = true,
        .xdg_toplevel = (struct xdg_toplevel *)(uintptr_t)0x1234,
        .last_button_seat = &seat,
        .locked_size = false,
    };

    begin_dragging(&wl);

    require(toplevel_move_calls == 0,
            "embedded begin_dragging must be a no-op even with a toplevel");
    require(put_key_calls == 0,
            "embedded begin_dragging must not emit MP_INPUT_RELEASE_ALL");
}

static void test_standalone_valid_toplevel_begins_drag(void)
{
    reset_counters();
    struct vo vo = {0};
    struct xdg_toplevel *fake_toplevel = (struct xdg_toplevel *)(uintptr_t)0x1234;
    struct wl_seat *fake_seat = (struct wl_seat *)(uintptr_t)0x5678;
    struct vo_wayland_seat seat = {
        .seat = fake_seat,
        .pointer_button_serial = 123,
    };
    struct vo_wayland_state wl = {
        .vo = &vo,
        .embedded = false,
        .xdg_toplevel = fake_toplevel,
        .last_button_seat = &seat,
        .locked_size = false,
    };

    begin_dragging(&wl);

    require(toplevel_move_calls == 1,
            "standalone begin_dragging must still call xdg_toplevel_move");
    require(last_move_toplevel == fake_toplevel,
            "standalone begin_dragging passed wrong xdg_toplevel");
    require(last_move_seat == fake_seat,
            "standalone begin_dragging passed wrong wl_seat");
    require(last_move_serial == 123,
            "standalone begin_dragging passed wrong pointer_button_serial");
    require(wl.last_button_seat == NULL,
            "standalone begin_dragging must clear last_button_seat");
    require(put_key_calls == 1 && last_put_key == MP_INPUT_RELEASE_ALL,
            "standalone begin_dragging must emit MP_INPUT_RELEASE_ALL");
}

int main(void)
{
    test_embedded_null_toplevel_is_noop();
    test_standalone_null_toplevel_is_noop();
    test_embedded_non_null_toplevel_is_still_noop();
    test_standalone_valid_toplevel_begins_drag();
    puts("ok: actual mpv Wayland begin_dragging guards embedded/NULL toplevel and preserves standalone drag");
    return 0;
}
