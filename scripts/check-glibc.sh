#!/bin/sh
# Перевіряє, що ELF-файли не вимагають glibc новішої за базову.
#
#   scripts/check-glibc.sh <базова-версія> <файл>...
#
# Джерело правди — таблиця вимог версій (.gnu.version_r, `readelf -V`): саме її
# звіряє динамічний завантажувач під час запуску. Враховуються ВСІ вимоги
# GLIBC_*, зокрема ті, що походять від слабких (weak) символів: завантажувач
# відмовляє у запуску через відсутню версію незалежно від слабкості символу.
# Виводить найбільшу версію для кожного файлу; код 1 — якщо вона вища за базову.

set -eu

[ $# -ge 2 ] || {
    printf 'Використання: %s <базова-версія> <файл>...\n' "$0" >&2
    exit 2
}
BASE=$1
shift
command -v readelf >/dev/null 2>&1 || {
    printf 'Помилка: немає readelf\n' >&2
    exit 2
}

status=0
for file in "$@"; do
    [ -f "$file" ] || {
        printf 'Помилка: немає файлу %s\n' "$file" >&2
        exit 2
    }
    versions=$(LC_ALL=C readelf -V --wide "$file" |
        sed -n '/\.gnu\.version_r/,$p' |
        grep -o 'Name: GLIBC_[0-9][0-9.]*' | sed 's/Name: GLIBC_//' | sort -uV)
    max=$(printf '%s\n' "$versions" | tail -n 1)
    if [ -z "$max" ]; then
        printf '%s: вимог glibc немає\n' "$file"
        continue
    fi
    if [ "$(printf '%s\n%s\n' "$BASE" "$max" | sort -V | tail -n 1)" != "$BASE" ]; then
        printf '%s: потрібна glibc %s — вище за базову %s. Символи:\n' "$file" "$max" "$BASE" >&2
        too_new=$(printf '%s\n' "$versions" | while read -r v; do
            [ "$(printf '%s\n%s\n' "$BASE" "$v" | sort -V | tail -n 1)" = "$BASE" ] || printf 'GLIBC_%s\n' "$v"
        done)
        for v in $too_new; do
            LC_ALL=C objdump -T "$file" | grep -F "($v)" | awk '{print "    " $NF " " $(NF-1)}' >&2
        done
        status=1
    else
        printf '%s: glibc ≥ %s (базова %s) — гаразд\n' "$file" "$max" "$BASE"
    fi
done
exit $status
