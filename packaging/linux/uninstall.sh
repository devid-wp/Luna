#!/bin/sh
# Видалення Luna, встановленої скриптом install.sh. Видаляє лише файли зі списку,
# який склав install.sh. Luna не зберігає даних занять, тож більше нічого не лишається.

set -eu

DATA_HOME=${XDG_DATA_HOME:-$HOME/.local/share}
APP_DIR=$HOME/.local/lib/luna
MANIFEST=$APP_DIR/installed-files

if [ ! -f "$MANIFEST" ]; then
    printf 'Luna не встановлено (немає %s).\n' "$MANIFEST"
    exit 0
fi

while IFS= read -r file; do
    [ -n "$file" ] || continue
    case $file in
        "$APP_DIR"/* | "$DATA_HOME"/applications/luna.desktop | \
            "$DATA_HOME"/icons/hicolor/scalable/apps/luna.svg) rm -f -- "$file" ;;
        */luna)
            # Посилання в ~/.local/bin прибираємо, лише якщо воно веде до Luna.
            if [ -L "$file" ] && [ "$(readlink -- "$file")" = "$APP_DIR/luna" ]; then
                rm -f -- "$file"
            fi
            ;;
        *) printf 'Пропущено (не належить Luna): %s\n' "$file" >&2 ;;
    esac
done <"$MANIFEST"

rm -f -- "$MANIFEST"
rmdir -- "$APP_DIR" 2>/dev/null || true

command -v update-desktop-database >/dev/null 2>&1 &&
    update-desktop-database -q "$DATA_HOME/applications" 2>/dev/null || true
command -v gtk-update-icon-cache >/dev/null 2>&1 &&
    gtk-update-icon-cache -q -t "$DATA_HOME/icons/hicolor" 2>/dev/null || true

printf 'Luna видалено.\n'
if [ -e /usr/libexec/luna/luna-net-helper ]; then
    printf 'Системний помічник мережі лишився. Видалення (адміністратор): sudo /usr/libexec/luna/install-helper.sh --remove\n'
fi
