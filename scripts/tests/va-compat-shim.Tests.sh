#!/usr/bin/env bash
# Behavioural test for the private libokp-va-compat.so.0 VA-API 1.20 shim (#1164).
set -euo pipefail
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
SRC="$ROOT/rust/packaging/linux/okp-va-compat.c"
[[ -f "$SRC" ]] || { echo "FAIL: missing $SRC" >&2; exit 1; }
CC_BIN="${CC:-}"
if [[ -z "$CC_BIN" ]]; then
  if [[ -x /usr/bin/cc ]]; then
    CC_BIN=/usr/bin/cc
  else
    CC_BIN=cc
  fi
fi

WORK="$(mktemp -d -t okp-va-compat-test.XXXXXX)"
trap 'rm -rf -- "$WORK"' EXIT

# 1. Simulate Ubuntu 24.04 libva 1.20 (exports vaMapBuffer, NO vaMapBuffer2).
cat >"$WORK/libva_old.c" <<'EOF'
#include <stddef.h>
int vaMapBuffer(void *dpy, unsigned int buf_id, void **pbuf) {
    (void)dpy;
    *pbuf = (void *)(size_t)(buf_id + 100);
    return 42;
}
EOF
"$CC_BIN" -shared -fPIC -Wl,-soname,libva_stub.so.0 "$WORK/libva_old.c" -o "$WORK/libva_stub.so.0"
"$CC_BIN" -shared -fPIC -Wl,-soname,libokp-va-compat.so.0 "$SRC" \
  -L"$WORK" -Wl,--no-as-needed -l:libva_stub.so.0 -ldl -Wl,-rpath,'$ORIGIN' \
  -o "$WORK/libokp-va-compat.so.0"

cat >"$WORK/caller.c" <<'EOF'
#include <stdint.h>
#include <stdio.h>
extern int vaMapBuffer2(void *dpy, unsigned int buf_id, void **pbuf, uint32_t flags);
int main(void) {
    void *p = NULL;
    int rc = vaMapBuffer2(NULL, 7, &p, 3);
    printf("rc=%d ptr=%zu\n", rc, (size_t)p);
    return 0;
}
EOF
"$CC_BIN" "$WORK/caller.c" -L"$WORK" -l:libokp-va-compat.so.0 -Wl,-rpath,"$WORK" -o "$WORK/caller_old"
out_old="$("$WORK/caller_old")"
[[ "$out_old" == "rc=42 ptr=107" ]] || { echo "FAIL: old libva fallback returned: $out_old" >&2; exit 1; }

# 2. Simulate Debian 13 / Ubuntu 26.04 libva 1.22 (exports both vaMapBuffer and vaMapBuffer2).
cat >"$WORK/libva_new.c" <<'EOF'
#include <stddef.h>
#include <stdint.h>
int vaMapBuffer(void *dpy, unsigned int buf_id, void **pbuf) {
    (void)dpy;
    *pbuf = (void *)(size_t)(buf_id + 100);
    return 42;
}
int vaMapBuffer2(void *dpy, unsigned int buf_id, void **pbuf, uint32_t flags) {
    (void)dpy;
    *pbuf = (void *)(size_t)(buf_id + 200 + flags);
    return 84;
}
EOF
mkdir -p "$WORK/new"
"$CC_BIN" -shared -fPIC -Wl,-soname,libva_stub.so.0 "$WORK/libva_new.c" -o "$WORK/new/libva_stub.so.0"
cp "$WORK/libokp-va-compat.so.0" "$WORK/new/libokp-va-compat.so.0"
"$CC_BIN" "$WORK/caller.c" -L"$WORK/new" -l:libokp-va-compat.so.0 -Wl,-rpath,"$WORK/new" -o "$WORK/new/caller_new"
out_new="$("$WORK/new/caller_new")"
[[ "$out_new" == "rc=84 ptr=210" ]] || { echo "FAIL: new libva passthrough returned: $out_new" >&2; exit 1; }

echo "ok: libokp-va-compat.so.0 falls back to vaMapBuffer on libva 1.20 and delegates to vaMapBuffer2 on libva 1.22+"
