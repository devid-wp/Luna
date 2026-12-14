#!/bin/sh
# Перевірка, що готовий архів Luna працює без Rust і Cargo.
#
#   scripts/check-standalone.sh dist/luna-<версія>-linux-x86_64.tar.gz
#
# Запускає все в пісочниці bubblewrap (`bwrap`), де:
#   * домашня тека порожня (немає ~/.cargo, ~/.rustup і вихідного коду Luna);
#   * /opt порожня (там лежать бінарні тулчейни, напр. Gentoo rust-bin);
#   * PATH містить лише системні теки.
# Усередині: перевірка контрольної суми, install.sh --check, install.sh,
# перевірка ярлика, luna --version/--help, запуск через ярлик (gtk-launch або gio),
# очікування, поки ВИ закриєте вікно Luna, і uninstall.sh.
#
# Це наближення «машини без Rust», а не її заміна: системні бібліотеки й
# компілятор C лишаються видимими. Остаточна перевірка — docs/TEST_STANDALONE.md.

set -eu

[ $# -eq 1 ] || {
    echo "Використання: $0 <архів luna-…-linux-x86_64.tar.gz>" >&2
    exit 2
}
command -v bwrap >/dev/null 2>&1 || {
    echo "Потрібен bubblewrap (bwrap)." >&2
    exit 1
}

ARCHIVE=$(CDPATH='' cd -- "$(dirname -- "$1")" && pwd)/$(basename -- "$1")
[ -f "$ARCHIVE" ] && [ -f "$ARCHIVE.sha256" ] || {
    echo "Немає $ARCHIVE або $ARCHIVE.sha256" >&2
    exit 1
}
RUNTIME=${XDG_RUNTIME_DIR:?немає XDG_RUNTIME_DIR — запускайте з графічної сесії}

# Сокет сесійної шини, якщо він лежить у /tmp (у /run/user він і так видимий).
extra=
case ${DBUS_SESSION_BUS_ADDRESS:-} in
    unix:path=/tmp/*)
        sock=${DBUS_SESSION_BUS_ADDRESS#unix:path=}
        sock=${sock%%,*}
        extra="--bind $sock $sock"
        ;;
esac
[ -d /tmp/.X11-unix ] && extra="$extra --bind /tmp/.X11-unix /tmp/.X11-unix"
[ -d /dev/dri ] && extra="$extra --dev-bind /dev/dri /dev/dri"

INSIDE=$(mktemp)
trap 'rm -f "$INSIDE"' EXIT
cat >"$INSIDE" <<'EOF'
set -eu
step() { printf '\n== %s ==\n' "$*"; }
step "середовище"
for t in cargo rustc rustup; do
    if command -v "$t" >/dev/null 2>&1; then echo "✗ $t доступний: $(command -v "$t")"; exit 1; fi
    echo "✓ $t недоступний"
done
[ -d "$HOME/.cargo" ] && { echo "✗ ~/.cargo видно"; exit 1; }
echo "✓ ~/.cargo і ~/.rustup недоступні"

mkdir -p "$HOME/download" && cp /tmp/check/archive.tar.gz /tmp/check/archive.tar.gz.sha256 "$HOME/download/"
cd "$HOME/download"
step "контрольна сума"
# У .sha256 записано справжню назву архіву.
name=$(cut -d' ' -f3 archive.tar.gz.sha256 | sed 's/^\*//')
mv archive.tar.gz "$name" && sha256sum -c archive.tar.gz.sha256
tar -xzf "$name"
cd luna-*-linux-x86_64

step "install.sh --check"
./install.sh --check
step "install.sh"
./install.sh
step "ярлик"
desktop="$HOME/.local/share/applications/luna.desktop"
if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$desktop" && echo "✓ desktop-file-validate"
fi
grep -E '^(Name|Exec|Icon|StartupWMClass)=' "$desktop"

step "параметри"
"$HOME/.local/lib/luna/luna" --version
"$HOME/.local/lib/luna/luna" --help >/dev/null && echo "✓ --help"
if "$HOME/.local/lib/luna/luna" --bogus 2>/dev/null; then echo "✗ невідомий параметр прийнято"; exit 1; fi
echo "✓ невідомий параметр відхилено"

step "запуск через ярлик"
cd /
if command -v gtk-launch >/dev/null 2>&1; then gtk-launch luna
elif command -v gio >/dev/null 2>&1; then gio launch "$desktop"
else "$HOME/.local/lib/luna/luna" & fi
sleep 3
pgrep -x luna >/dev/null || { echo "✗ Luna не запустилась"; exit 1; }
echo "✓ Luna запущено. Перевірте вікно (заняття, QR, демонстрацію) і ЗАКРИЙТЕ його."
i=0
while pgrep -x luna >/dev/null; do
    sleep 1
    i=$((i + 1))
    [ $i -lt 600 ] || { echo "✗ Luna не завершилась за 10 хв"; exit 1; }
done
echo "✓ процес Luna завершився після закриття вікна"

step "видалення"
"$HOME/.local/lib/luna/uninstall.sh"
left=$(find "$HOME/.local" \( -type f -o -type l \) ! -name mimeinfo.cache ! -name icon-theme.cache)
[ -z "$left" ] || { echo "✗ лишились файли:"; echo "$left"; exit 1; }
echo "✓ файлів Luna не лишилося"
printf '\nУсі автоматичні кроки пройдено.\n'
EOF

# shellcheck disable=SC2086
bwrap \
    --ro-bind / / \
    --dev /dev --proc /proc \
    --tmpfs /opt --tmpfs /tmp \
    --tmpfs "$HOME" \
    --bind "$RUNTIME" "$RUNTIME" \
    $extra \
    --ro-bind "$ARCHIVE" /tmp/check/archive.tar.gz \
    --ro-bind "$ARCHIVE.sha256" /tmp/check/archive.tar.gz.sha256 \
    --ro-bind "$INSIDE" /tmp/check/inside.sh \
    --die-with-parent \
    --setenv PATH /usr/local/bin:/usr/bin:/bin \
    --setenv HOME "$HOME" \
    --unsetenv XDG_DATA_HOME --unsetenv CARGO_HOME --unsetenv RUSTUP_HOME \
    sh /tmp/check/inside.sh
