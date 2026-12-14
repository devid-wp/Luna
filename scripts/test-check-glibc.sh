#!/bin/sh
# Самоперевірка scripts/check-glibc.sh: файл зі слабким посиланням на функцію
# новішої glibc мусить бути відхилений (саме така помилка була в 0.4.0-beta.1:
# pidfd_spawnp/pidfd_getpid → GLIBC_2.39 при заявлених 2.34).
#
# Потрібні cc і glibc ≥ 2.39 на машині збирання (інакше тест пропускається).

set -eu
ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
CHECK="$ROOT/scripts/check-glibc.sh"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

command -v cc >/dev/null 2>&1 || {
    echo "test-check-glibc: немає cc — пропущено"
    exit 0
}

cat >"$TMP/weak.c" <<'C'
#include <stdio.h>
extern int pidfd_getpid(int) __attribute__((weak));
int main(void) { printf("%d\n", pidfd_getpid != 0); return 0; }
C
cat >"$TMP/plain.c" <<'C'
#include <stdio.h>
int main(void) { puts("ok"); return 0; }
C
cc -O0 -o "$TMP/weak" "$TMP/weak.c"
cc -O0 -o "$TMP/plain" "$TMP/plain.c"

if ! LC_ALL=C readelf -V "$TMP/weak" | grep -q 'GLIBC_2\.39'; then
    echo "test-check-glibc: системна glibc старша за 2.39 не має pidfd_getpid — пропущено"
    exit 0
fi

fail() {
    echo "test-check-glibc: ПОМИЛКА — $*" >&2
    exit 1
}

sh "$CHECK" 2.34 "$TMP/plain" >/dev/null || fail "простий файл відхилено"
if sh "$CHECK" 2.34 "$TMP/weak" >/dev/null 2>&1; then
    fail "слабке посилання на GLIBC_2.39 не помічено"
fi
sh "$CHECK" 2.39 "$TMP/weak" >/dev/null || fail "GLIBC_2.39 відхилено при базовій 2.39"
echo "test-check-glibc: гаразд (слабкі символи враховуються)"
