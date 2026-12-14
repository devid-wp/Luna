#!/bin/sh
# Збирання релізу Luna для Linux (x86_64): portable-архів із готовим бінарником,
# ярликом, іконкою, скриптами встановлення та інструкцією.
#
#   scripts/release-linux.sh            → dist/luna-<версія>-linux-x86_64.tar.gz
#
# Потрібні: Rust (rust-version з Cargo.toml), компілятор C/C++, binutils (readelf,
# objdump), tar, gzip, sha256sum. Кінцевому користувачу нічого з цього не потрібно.
#
# Відтворюваність: залежності — лише з Cargo.lock (--locked); шляхи збирача
# прибираються з бінарника; дати й власники файлів в архіві фіксовані
# (SOURCE_DATE_EPOCH, за замовчуванням — час останнього коміту).

set -eu

ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

fail() {
    printf 'Помилка: %s\n' "$*" >&2
    exit 1
}

for tool in cargo readelf objdump strings tar gzip sha256sum; do
    command -v "$tool" >/dev/null 2>&1 || fail "немає інструмента $tool"
done
[ "$(uname -m)" = x86_64 ] || fail "скрипт збирає лише x86_64"

# Базова glibc релізу: Ubuntu 22.04 (2.35), Debian 12 (2.36), RHEL 9 (2.34).
# Бінарники з вимогою новішої версії реліз не пропускає (scripts/check-glibc.sh).
GLIBC_BASELINE=2.34
sh scripts/test-check-glibc.sh || fail "самоперевірка scripts/check-glibc.sh не пройшла"

VERSION=$(cargo pkgid -p luna | sed 's/.*[#@]//')
NAME=luna-$VERSION-linux-x86_64
TARGET_DIR=$ROOT/target/dist
STAGE=$ROOT/dist/$NAME
BIN=$TARGET_DIR/release/luna

: "${SOURCE_DATE_EPOCH:=$(git log -1 --format=%ct 2>/dev/null || date +%s)}"
export SOURCE_DATE_EPOCH

printf 'Luna %s: збирання release…\n' "$VERSION"
# Шляхи збирача (домашня тека, реєстр Cargo, тека проєкту) не потрапляють у файл.
CARGO_HOME_DIR=${CARGO_HOME:-$HOME/.cargo}
# Для rustc виграє останнє збіжне правило, тож загальне ($HOME) — першим.
RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~ --remap-path-prefix=$CARGO_HOME_DIR=cargo --remap-path-prefix=$ROOT=luna"
CFLAGS="${CFLAGS:-} -ffile-prefix-map=$ROOT=luna -ffile-prefix-map=$CARGO_HOME_DIR=cargo -ffile-prefix-map=$HOME=~"
CXXFLAGS="${CXXFLAGS:-} -ffile-prefix-map=$ROOT=luna -ffile-prefix-map=$CARGO_HOME_DIR=cargo -ffile-prefix-map=$HOME=~"
export RUSTFLAGS CFLAGS CXXFLAGS
# Окрема тека: інші RUSTFLAGS не скидають кеш звичайних збірок.
cargo build --release --locked -p luna -p luna-network --bin luna --bin luna-net-helper --target-dir "$TARGET_DIR"
HELPER=$TARGET_DIR/release/luna-net-helper

# ---- перевірки бінарника ----

"$BIN" --version | grep -qx "Luna $VERSION" || fail "luna --version не збігається з $VERSION"

for f in "$BIN" "$HELPER"; do
    if strings -n 8 "$f" | grep -q -- "$HOME"; then
        fail "у $f лишилися шляхи $HOME"
    fi
done
# Усі вимоги версій glibc, зокрема від слабких символів, — не вище базової.
sh scripts/check-secrets.sh "$BIN" "$HELPER" || fail "знайдено вбудовані секрети (див. вище)"
sh scripts/check-glibc.sh "$GLIBC_BASELINE" "$BIN" "$HELPER" ||
    fail "бінарники вимагають glibc новішу за $GLIBC_BASELINE (див. вище); додайте обгортку в desktop/compat або network/compat"

NEEDED=$(readelf -d "$BIN" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p')
# Дозволені прямі залежності. Нова тут — свідоме рішення: оновіть список і README.
ALLOWED="libpipewire-0.3.so.0 libfontconfig.so.1 libstdc++.so.6 libgcc_s.so.1 libm.so.6 libc.so.6 ld-linux-x86-64.so.2"
for lib in $NEEDED; do
    case " $ALLOWED " in
        *" $lib "*) ;;
        *) fail "нова пряма залежність $lib — перевірте її й додайте до ALLOWED і документації" ;;
    esac
done
if readelf -d "$BIN" | grep -Eq 'RPATH|RUNPATH'; then
    fail "бінарник має RPATH/RUNPATH — він не має шукати бібліотеки поза системою"
fi

# Мінімальна версія glibc: найбільша серед УСІХ вимог версій (.gnu.version_r) обох
# файлів — так само, як їх звіряє завантажувач, без винятку для слабких символів.
GLIBC_MIN=$(LC_ALL=C readelf -V --wide "$BIN" "$HELPER" | grep -o 'Name: GLIBC_[0-9][0-9.]*' | sed 's/Name: GLIBC_//' | sort -uV | tail -n 1)
GLIBCXX_MIN=$(objdump -T "$BIN" | grep -o 'GLIBCXX_[0-9.]*' | sed 's/GLIBCXX_//' | sort -uV | tail -n 1)
DLOPEN=$(strings -n 6 "$BIN" | grep -oE 'lib(wayland-(client|egl|cursor)|xkbcommon(-x11)?|EGL|GL|X11(-xcb)?|Xcursor|Xi|Xrender)\.so\.[0-9]+' | sort -u | tr '\n' ' ')

# ---- тека релізу ----

rm -rf "$STAGE" "$ROOT/dist/$NAME.tar.gz" "$ROOT/dist/$NAME.tar.gz.sha256"
mkdir -p "$STAGE"
install -m 755 "$BIN" "$STAGE/luna"
# Помічник мережі заняття (власний DHCP, без NetworkManager — ще й точка доступу).
install -m 755 "$HELPER" "$STAGE/luna-net-helper"
# hostapd потрібен лише на системах без NetworkManager. Якщо вказано готовий
# статичний hostapd (HOSTAPD=шлях), він їде в архіві поруч із помічником.
if [ -n "${HOSTAPD:-}" ]; then
    install -m 755 "$HOSTAPD" "$STAGE/hostapd"
else
    printf 'Увага: hostapd не додано (HOSTAPD не задано) — без NetworkManager мережу заняття можна створити лише із системним hostapd.\n' >&2
fi
install -m 755 packaging/linux/install.sh packaging/linux/uninstall.sh packaging/linux/install-helper.sh "$STAGE/"
install -m 644 packaging/linux/README.md packaging/linux/luna.desktop.in packaging/linux/luna.svg "$STAGE/"
printf '%s\n' "$VERSION" >"$STAGE/VERSION"

{
    printf 'Luna %s — системні залежності цієї збірки (згенеровано скриптом релізу).\n\n' "$VERSION"
    printf 'Мінімальна glibc: %s (усі вимоги версій luna і luna-net-helper, перевірено readelf -V)\n' "$GLIBC_MIN"
    printf 'Мінімальна libstdc++ (GLIBCXX): %s\n\n' "${GLIBCXX_MIN:-—}"
    printf 'Обов'"'"'язкові бібліотеки (без них Luna не запуститься):\n'
    for lib in $NEEDED; do printf '  %s\n' "$lib"; done
    printf '\nБібліотеки, які вікно відкриває під час роботи (досить Wayland або X11; без OpenGL — програмне малювання):\n'
    for lib in $DLOPEN; do printf '  %s\n' "$lib"; done
    printf '\nСлужби для демонстрації екрана: PipeWire, xdg-desktop-portal і його backend для вашого оточення.\n'
    printf 'Сторінка учня, іконки й опис інтерфейсу вбудовані у файл luna; шрифти — системні (fontconfig).\n'
    printf '\nСистемний помічник мережі (лише для «Створити мережу»): /usr/libexec/luna/luna-net-helper,\n'
    printf 'власник root, права 0755, cap_net_bind_service; встановлює адміністратор: sudo ./install-helper.sh.\n'
    printf 'Без NetworkManager додатково потрібен hostapd (системний або з архіву через install-helper.sh) і права root (pkexec + агент polkit).\n'
} >"$STAGE/DEPENDENCIES.txt"

# Встановлення помічника: root:root 0755, можливість, довіра, ідемпотентність,
# відновлення після перерваного встановлення, --remove (пісочниця bwrap, без sudo).
sh scripts/test-install-helper.sh "$STAGE" || fail "перевірка install-helper.sh не пройшла"

# ---- архів ----

TAR_OPTS="--sort=name --mtime=@$SOURCE_DATE_EPOCH --owner=0 --group=0 --numeric-owner --format=gnu"
# shellcheck disable=SC2086
tar -C "$ROOT/dist" $TAR_OPTS -cf - "$NAME" | gzip -9n >"$ROOT/dist/$NAME.tar.gz"
(cd "$ROOT/dist" && sha256sum "$NAME.tar.gz" >"$NAME.tar.gz.sha256")

printf '\nГотово: dist/%s.tar.gz\n' "$NAME"
printf '  glibc ≥ %s; прямі залежності: %s\n' "$GLIBC_MIN" "$(echo $NEEDED)"
printf '  SHA-256: %s\n' "$(cut -d' ' -f1 "$ROOT/dist/$NAME.tar.gz.sha256")"
printf '\nЗбірка запуститься лише там, де glibc не старша за %s (див. docs/RELEASE.md).\n' "$GLIBC_MIN"
