"""Per-run verdict for smoke-linux-cold-launch-video.sh (#771).

Reads a WAYLAND_DEBUG=client trace and reports whether every nested
subsurface the client added (one whose parent is itself a subsurface: the
player's embed parent and mpv's video tree under it) was followed by a commit
of its parent. The GTK toplevel is left out: its commits belong to GTK, and a
headless compositor may never map it. Adding a subsurface is
double-buffered on the parent: until the parent commits, the child (here,
mpv's DMA-BUF video tree) is not shown, however many frames it attaches.

Prints one line: `video ...`, `no-video ...` or `fault ...`.
"""

import re
import sys

GET_SUBSURFACE = re.compile(
    r"-> wl_subcompositor#\d+\.get_subsurface\(new id wl_subsurface#(\d+), "
    r"wl_surface#(\d+), wl_surface#(\d+)\)"
)
SUBSURFACE_DESTROY = re.compile(r"-> wl_subsurface#(\d+)\.destroy\(\)")
SURFACE_COMMIT = re.compile(r"-> wl_surface#(\d+)\.commit\(\)")
DMABUF_SELECTED = "Wayland DMA-BUF video output: VA-API"
DMABUF_ATTACH = re.compile(r"-> zwp_linux_buffer_params_v1#\d+\.(create_immed|create)\(")


def verdict(lines):
    pending = {}
    children = set()
    subsurfaces = 0
    dmabuf_selected = False
    dmabuf_buffers = 0
    for line in lines:
        if DMABUF_SELECTED in line:
            dmabuf_selected = True
        if DMABUF_ATTACH.search(line):
            dmabuf_buffers += 1
        match = GET_SUBSURFACE.search(line)
        if match:
            subsurface, child, parent = match.groups()
            children.add(child)
            if parent in children:
                pending[subsurface] = parent
                subsurfaces += 1
            continue
        match = SUBSURFACE_DESTROY.search(line)
        if match:
            pending.pop(match.group(1), None)
            continue
        match = SURFACE_COMMIT.search(line)
        if match:
            parent = match.group(1)
            for subsurface in [s for s, p in pending.items() if p == parent]:
                del pending[subsurface]
    detail = f"subsurfaces={subsurfaces} dmabuf_buffers={dmabuf_buffers}"
    if not dmabuf_selected:
        return f"fault dmabuf-output-not-selected {detail}"
    if dmabuf_buffers == 0:
        return f"fault no-dmabuf-frames {detail}"
    if pending:
        parents = ",".join(sorted(set(pending.values())))
        return f"no-video uncommitted-parents={parents} {detail}"
    return f"video {detail}"


def main(paths):
    lines = []
    for path in paths:
        with open(path, errors="replace") as handle:
            lines.extend(handle)
    print(verdict(lines))


if __name__ == "__main__":
    main(sys.argv[1:])
