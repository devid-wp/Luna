#!/bin/sh
# Перевіряє, що у вихідному коді й готових файлах немає вбудованих секретів Luna.
#
#   scripts/check-secrets.sh [файл-бінарника]...
#
# * немає постійного пароля Wi-Fi (колишній PROJECT_PASSWORD і його значення);
# * немає рядка `wpa_passphrase=` з конкретним значенням у коді (лише шаблон);
# * пароль мережі й токен учнів створюються генератором (`password::generate`,
#   `AccessToken::generate` з getrandom) — перевіряється наявність цих викликів;
# * у переданих бінарниках немає колишнього значення пароля.
# Код 1 — знайдено проблему.

set -eu
ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
status=0
bad() {
    printf 'check-secrets: %s\n' "$*" >&2
    status=1
}

# Значення, яке було вбудоване до 0.4.0-beta.2 (не має з'явитися знову).
OLD='Luna-Klas'"-2026"
SOURCES="core network desktop server protocol media clients packaging"

if grep -rnI --exclude-dir=target -e 'PROJECT_PASSWORD' -e "$OLD" $SOURCES; then
    bad "у вихідному коді знайдено постійний пароль мережі"
fi
if grep -rnIE --exclude-dir=target 'wpa_passphrase=[^{\n]{8,}' $SOURCES; then
    bad "у коді знайдено конкретне значення wpa_passphrase"
fi
grep -q 'getrandom::fill' network/src/password.rs || bad "пароль мережі не з CSPRNG (network/src/password.rs)"
grep -q 'getrandom::fill' core/src/access.rs || bad "токен учнів не з CSPRNG (core/src/access.rs)"
grep -q 'NetworkConfig::for_new_session' desktop/src/controller.rs ||
    bad "контролер не створює новий пароль для мережі заняття"

for bin in "$@"; do
    if strings -n 8 "$bin" | grep -qF "$OLD"; then
        bad "$bin містить колишній постійний пароль"
    fi
done

[ $status -eq 0 ] && echo "check-secrets: гаразд (постійних паролів і токенів немає)"
exit $status
