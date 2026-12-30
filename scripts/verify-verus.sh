#!/bin/sh
set -eu
VERUS_BIN="${VERUS_BIN:-$(command -v verus || true)}"
if [ -z "$VERUS_BIN" ]; then
    echo "ERROR: 'verus' no esta instalado o no figura en PATH." >&2
    exit 1
fi
verify() {
OUT=$("$VERUS_BIN" --no-cheating --no-external-by-default -V spinoff-all --rlimit 10 -D warnings -V check-api-safety --crate-type=lib "$@" crates/mi-core/src/verified.rs 2>&1)
printf '%s\n' "$OUT"
if ! printf '%s\n' "$OUT" | grep -Eq 'verification results::[[:space:]]+[1-9][0-9]*[[:space:]]+verified,[[:space:]]+0[[:space:]]+errors'; then
    echo "ERROR: Verus no reporto verificacion limpia (>0 verified, 0 errors)." >&2
    exit 1
fi

}
verify
verify --cfg 'feature="large-pages"'
