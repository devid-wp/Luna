#!/bin/sh
# Встановлення Luna для поточного користувача. Права адміністратора не потрібні,
# Rust і Cargo теж: у цій теці вже лежить готовий виконуваний файл.
#
#   ./install.sh          перевірити систему й установити
#   ./install.sh --check  лише перевірити, чи запуститься Luna на цій системі
#   ./install.sh --force  установити, навіть якщо перевірка знайшла проблеми
#
# Системний помічник мережі заняття (для «Створити мережу») встановлює окремо
# адміністратор: sudo ./install-helper.sh (див. README.md). Його файли лежать у
# /usr/libexec/luna і належать root; у домашню теку привілейовані файли не
# копіюються.

set -eu

SRC=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
DATA_HOME=${XDG_DATA_HOME:-$HOME/.local/share}
APP_DIR=$HOME/.local/lib/luna
BIN_DIR=$HOME/.local/bin
DESKTOP_DIR=$DATA_HOME/applications
ICON_DIR=$DATA_HOME/icons/hicolor/scalable/apps
MANIFEST=$APP_DIR/installed-files

say() { printf '%s\n' "$*"; }
warn() { printf 'Увага: %s\n' "$*" >&2; }
fail() {
    printf 'Помилка: %s\n' "$*" >&2
    exit 1
}

mode=install
force=0
case ${1:-} in
    '') ;;
    --check) mode=check ;;
    --force) force=1 ;;
    -h | --help)
        sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'
        exit 0
        ;;
    *) fail "невідомий параметр «$1». Довідка: ./install.sh --help" ;;
esac

[ -x "$SRC/luna" ] || fail "поруч зі скриптом немає файлу luna. Розпакуйте архів повністю."
[ -x "$SRC/luna-net-helper" ] || fail "поруч зі скриптом немає файлу luna-net-helper. Розпакуйте архів повністю."
[ -f "$SRC/install-helper.sh" ] || fail "поруч зі скриптом немає файлу install-helper.sh. Розпакуйте архів повністю."
SYSTEM_HELPER=/usr/libexec/luna/luna-net-helper

# ---- перевірка системи ----

problems=0
problem() {
    printf '  ✗ %s\n' "$*"
    problems=$((problems + 1))
}
ok() { printf '  ✓ %s\n' "$*"; }
note() { printf '  • %s\n' "$*"; }

have() { command -v "$1" >/dev/null 2>&1; }

# Чи знає динамічний завантажувач про бібліотеку (для тих, що Luna відкриває сама).
have_lib() {
    for ldc in ldconfig /sbin/ldconfig /usr/sbin/ldconfig; do
        if have "$ldc"; then
            "$ldc" -p 2>/dev/null | awk -v lib="$1" '$1 == lib { found = 1 } END { exit !found }'
            return
        fi
    done
    return 2
}

say "Перевірка системи для Luna $(cat "$SRC/VERSION" 2>/dev/null || echo '')"

[ "$(uname -s)" = Linux ] || problem "ця збірка лише для Linux."
case $(uname -m) in
    x86_64 | amd64) ok "архітектура x86_64" ;;
    *) problem "ця збірка для x86_64, а процесор цієї системи — $(uname -m)." ;;
esac

# Бібліотеки, без яких файл навіть не завантажиться (і потрібна версія glibc).
if have ldd; then
    missing=$(ldd "$SRC/luna" 2>&1 | grep -E 'not found|version .* not found' || true)
    if [ -n "$missing" ]; then
        problem "бракує системних бібліотек або їхні версії застарі:"
        printf '%s\n' "$missing" | sed 's/^[[:space:]]*/      /'
    else
        ok "обов'язкові бібліотеки знайдено (PipeWire, fontconfig, libstdc++, glibc)"
    fi
else
    note "ldd недоступна — бібліотеки перевіряються лише пробним запуском."
fi

if version=$("$SRC/luna" --version 2>/dev/null); then
    ok "пробний запуск: $version"
else
    problem "luna --version не запустився на цій системі."
fi

# Бібліотеки, які вікно відкриває під час роботи.
check_optional() {
    # $1 — опис, далі — варіанти назв бібліотек (досить будь-якої).
    what=$1
    shift
    for lib in "$@"; do
        rc=0
        have_lib "$lib" || rc=$?
        case $rc in
            0)
                ok "$what ($lib)"
                return 0
                ;;
            2)
                note "$what: не вдалося перевірити (немає ldconfig)."
                return 0
                ;;
        esac
    done
    return 1
}

check_optional "Wayland" libwayland-client.so.0 ||
    check_optional "X11" libX11.so.6 ||
    problem "немає ні libwayland-client, ні libX11 — вікну нема де відкритися."
check_optional "розкладка клавіатури" libxkbcommon.so.0 ||
    problem "немає libxkbcommon (пакет libxkbcommon)."
check_optional "OpenGL" libEGL.so.1 libGL.so.1 ||
    note "OpenGL не знайдено — Luna малюватиме вікно програмно (повільніше, але працює)."

# Служби для демонстрації екрана. Без них Luna працює, але не покаже екран.
if have pgrep; then
    if pgrep -u "$(id -u)" -x pipewire >/dev/null 2>&1; then
        ok "PipeWire запущено"
    else
        warn "PipeWire не запущено: демонстрація екрана й звуку не працюватиме."
    fi
    # Назва процесу довша за 15 символів, тому шукаємо в командному рядку.
    if pgrep -u "$(id -u)" -f '(^|/)xdg-desktop-portal( |$)' >/dev/null 2>&1; then
        ok "xdg-desktop-portal запущено"
    else
        note "xdg-desktop-portal зараз не запущено (зазвичай він стартує сам на першу демонстрацію)."
    fi
fi

# Системний помічник потрібен лише для власної мережі заняття.
if [ -f "$SYSTEM_HELPER" ] && [ "$(stat -c %u "$SYSTEM_HELPER" 2>/dev/null)" = 0 ]; then
    if have getcap && getcap "$SYSTEM_HELPER" 2>/dev/null | grep -q cap_net_bind_service; then
        ok "системний помічник мережі: $SYSTEM_HELPER"
    else
        note "системний помічник мережі встановлено без cap_net_bind_service — система питатиме пароль адміністратора."
    fi
else
    note "системний помічник мережі не встановлено: «Створити мережу» недоступне, заняття в поточній мережі працює (встановлення: sudo ./install-helper.sh)."
fi

if [ "$problems" -gt 0 ]; then
    say ""
    say "Знайдено проблем: $problems. Встановіть пакети, яких бракує (див. README.md, розділ «Системні вимоги»)."
    if [ "$mode" = check ] || [ "$force" -eq 0 ]; then
        exit 1
    fi
    warn "встановлюю попри проблеми (--force)."
elif [ "$mode" = check ]; then
    say ""
    say "Система готова до запуску Luna."
    exit 0
fi

# ---- встановлення ----

# Шлях потрапляє в ярлик; символи, які там треба екранувати, не підтримуємо.
case $APP_DIR$DATA_HOME in
    *'"'* | *'`'* | *'$'* | *'\'* | *'&'* | *'|'* | *'
'*) fail "домашня тека містить символи, які не можна записати в ярлик: $HOME" ;;
esac

mkdir -p "$APP_DIR" "$BIN_DIR" "$DESKTOP_DIR" "$ICON_DIR"

# Через тимчасовий файл і перейменування: так можна оновити навіть запущену Luna.
put() {
    # $1 — джерело, $2 — ціль, $3 — права.
    tmp="$2.new.$$"
    cp -- "$1" "$tmp"
    chmod "$3" "$tmp"
    mv -f -- "$tmp" "$2"
}

put "$SRC/luna" "$APP_DIR/luna" 755
# Попередні версії клали помічник і hostapd у домашню теку — більше ні.
rm -f -- "$APP_DIR/luna-net-helper" "$APP_DIR/hostapd"
put "$SRC/uninstall.sh" "$APP_DIR/uninstall.sh" 755
put "$SRC/README.md" "$APP_DIR/README.md" 644
put "$SRC/VERSION" "$APP_DIR/VERSION" 644
put "$SRC/luna.svg" "$ICON_DIR/luna.svg" 644

awk -v exec="\"$APP_DIR/luna\"" -v tryexec="$APP_DIR/luna" -v dir="$APP_DIR" '
    { gsub(/@EXEC@/, exec); gsub(/@TRYEXEC@/, tryexec); gsub(/@DIR@/, dir); print }
' "$SRC/luna.desktop.in" >"$DESKTOP_DIR/luna.desktop.new.$$"
chmod 644 "$DESKTOP_DIR/luna.desktop.new.$$"
mv -f -- "$DESKTOP_DIR/luna.desktop.new.$$" "$DESKTOP_DIR/luna.desktop"

link=
if [ -L "$BIN_DIR/luna" ] || [ ! -e "$BIN_DIR/luna" ]; then
    ln -sfn "$APP_DIR/luna" "$BIN_DIR/luna"
    link="$BIN_DIR/luna"
else
    warn "$BIN_DIR/luna уже існує й не є посиланням Luna — команду luna не створено."
fi

{
    echo "$APP_DIR/luna"
    echo "$APP_DIR/uninstall.sh"
    echo "$APP_DIR/README.md"
    echo "$APP_DIR/VERSION"
    echo "$ICON_DIR/luna.svg"
    echo "$DESKTOP_DIR/luna.desktop"
    if [ -n "$link" ]; then echo "$link"; fi
} >"$MANIFEST"

if have desktop-file-validate; then
    desktop-file-validate "$DESKTOP_DIR/luna.desktop" || warn "ярлик має зауваження (див. вище), але має працювати."
fi
have update-desktop-database && update-desktop-database -q "$DESKTOP_DIR" 2>/dev/null || true
have gtk-update-icon-cache && gtk-update-icon-cache -q -t "$DATA_HOME/icons/hicolor" 2>/dev/null || true

# Мережа заняття: системний помічник встановлює адміністратор (sudo). Без нього
# Luna працює в поточній мережі.
if [ ! -f "$SYSTEM_HELPER" ] && [ -t 0 ] && have sudo; then
    say ""
    say "Встановити системний помічник для створення власної мережі заняття?"
    say "  Буде виконано: sudo \"$SRC/install-helper.sh\""
    say "  (файли в /usr/libexec/luna, власник root; потрібен пароль адміністратора)"
    printf 'Так / ні [т/Н]: '
    read -r answer || answer=
    case $answer in
        т | Т | так | Так | y | Y | yes)
            if sudo "$SRC/install-helper.sh"; then
                ok "системний помічник встановлено"
            else
                warn "помічник не встановлено — «Створити мережу» буде недоступне."
            fi
            ;;
        *) note "помічник не встановлено. Пізніше: sudo ./install-helper.sh" ;;
    esac
fi

say ""
say "Luna встановлено."
say "  Запуск: меню застосунків → «Luna»."
if [ -n "$link" ]; then
    case ":$PATH:" in
        *":$BIN_DIR:"*) say "  Або в терміналі: luna" ;;
        *) say "  Або в терміналі: $APP_DIR/luna (тека $BIN_DIR не входить у PATH)" ;;
    esac
fi
say "  Видалення: $APP_DIR/uninstall.sh"
if [ -f "$SYSTEM_HELPER" ]; then
    say "  Системний помічник: sudo /usr/libexec/luna/install-helper.sh --remove"
fi
