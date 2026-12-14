#!/bin/sh
# Системний помічник мережі заняття Luna. Потрібен лише для «Створити мережу»;
# заняття в поточній мережі працює без нього. Запускає адміністратор:
#
#   sudo ./install-helper.sh           встановити або оновити в /usr/libexec/luna/
#   sudo ./install-helper.sh --remove  видалити
#
# Що встановлюється:
#   * /usr/libexec/luna/                 тека, власник root, права 0755;
#   * /usr/libexec/luna/luna-net-helper  власник root, права 0755 (без setuid);
#     можливість cap_net_bind_service — лише порт DHCP 67, без пароля щоразу;
#   * /usr/libexec/luna/hostapd          лише якщо він є в архіві;
#   * /usr/libexec/luna/install-helper.sh — копія цього скрипту для видалення.
#
# Надійність: усе готується в тимчасовій теці /usr/libexec/.luna-new.<pid>
# (0700, root), перевіряється (власник, права, можливість) і лише потім
# підміняє /usr/libexec/luna перейменуванням. Перерване встановлення не лишає
# частково встановленого помічника на робочому шляху; залишки прибирає
# наступний запуск. Повторний запуск безпечний (ідемпотентний).
#
# Luna запускає з привілеями тільки ці файли й перевіряє перед запуском, що їх
# і теки над ними може змінювати лише root. Копії в домашній теці не працюють.

set -eu
umask 077
export LC_ALL=C
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

PARENT=/usr/libexec
DIR=$PARENT/luna
STAGE=$PARENT/.luna-new.$$
OLD=$PARENT/.luna-old.$$

say() { printf '%s\n' "$*"; }
fail() {
    printf 'Помилка: %s\n' "$*" >&2
    exit 1
}

[ "$(id -u)" = 0 ] || fail "потрібні права адміністратора: sudo $0 ${1:-}"

# Залишки перерваних запусків (будь-якого pid): тимчасові теки ніколи не є
# робочим шляхом, тож їх завжди можна видалити.
cleanup_leftovers() {
    for d in "$PARENT"/.luna-new.* "$PARENT"/.luna-old.*; do
        [ -e "$d" ] || [ -L "$d" ] || continue
        rm -rf -- "$d"
    done
}

# Власник root і без запису для групи/інших — для шляху й усіх тек над ним.
check_chain() {
    path=$1
    while :; do
        [ -L "$path" ] && fail "$path — символічне посилання."
        owner=$(stat -c %u -- "$path")
        mode=$(stat -c %a -- "$path")
        [ "$owner" = 0 ] || fail "$path належить не root (uid $owner)."
        case $mode in
            *[2367]? | *[2367]) fail "$path доступний для запису не лише root (права $mode)." ;;
        esac
        [ "$path" = / ] && break
        path=$(dirname -- "$path")
    done
}

remove() {
    cleanup_leftovers
    if [ -e "$DIR" ] || [ -L "$DIR" ]; then
        # Спершу атомарно прибираємо робочий шлях, потім — вміст.
        mv -- "$DIR" "$OLD"
        rm -rf -- "$OLD"
    fi
    say "Системний помічник Luna видалено."
}

case ${1:-} in
    '') ;;
    --remove)
        remove
        exit 0
        ;;
    -h | --help)
        sed -n '2,23p' "$0" | sed 's/^# \{0,1\}//'
        exit 0
        ;;
    *) fail "невідомий параметр «$1». Довідка: $0 --help" ;;
esac

SRC=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
[ -f "$SRC/luna-net-helper" ] || fail "поруч зі скриптом немає luna-net-helper. Розпакуйте архів повністю."
command -v setcap >/dev/null 2>&1 || say "Увага: немає setcap — система питатиме пароль адміністратора (pkexec) під час кожного створення мережі."

[ -d "$PARENT" ] || install -d -o root -g root -m 0755 "$PARENT"
check_chain "$PARENT"
cleanup_leftovers
if [ -L "$DIR" ]; then
    fail "$DIR — символічне посилання; видаліть його вручну й повторіть."
fi

trap 'rm -rf -- "$STAGE"' EXIT
trap 'exit 130' INT TERM HUP

# ---- підготовка в тимчасовій теці ----
install -d -o root -g root -m 0700 "$STAGE"
install -o root -g root -m 0755 "$SRC/luna-net-helper" "$STAGE/luna-net-helper"
if [ -f "$SRC/hostapd" ]; then
    install -o root -g root -m 0755 "$SRC/hostapd" "$STAGE/hostapd"
fi
install -o root -g root -m 0755 "$SRC/install-helper.sh" "$STAGE/install-helper.sh"
if command -v setcap >/dev/null 2>&1; then
    setcap cap_net_bind_service=+ep "$STAGE/luna-net-helper"
fi

# ---- перевірка до підміни ----
for f in "$STAGE"/*; do
    [ -f "$f" ] && [ ! -L "$f" ] || fail "$f — не звичайний файл."
    [ "$(stat -c '%u:%g %a' -- "$f")" = "0:0 755" ] || fail "$f: неочікувані власник або права ($(stat -c '%u:%g %a' -- "$f"))."
done
if command -v getcap >/dev/null 2>&1 && command -v setcap >/dev/null 2>&1; then
    getcap "$STAGE/luna-net-helper" | grep -q cap_net_bind_service ||
        fail "можливість cap_net_bind_service не встановилась."
fi
chmod 0755 "$STAGE"

# ---- підміна ----
# Між двома перейменуваннями робочого шляху на мить немає — Luna тоді просто
# повідомить, що помічник не встановлено; частково встановленого стану немає.
if [ -e "$DIR" ]; then
    mv -- "$DIR" "$OLD"
fi
mv -- "$STAGE" "$DIR"
rm -rf -- "$OLD"
trap - EXIT

check_chain "$DIR/luna-net-helper"
say "Системний помічник Luna встановлено: $DIR/luna-net-helper"
if command -v getcap >/dev/null 2>&1; then
    getcap "$DIR/luna-net-helper" | sed 's/^/  /'
fi
say "Видалення: sudo $DIR/install-helper.sh --remove"
