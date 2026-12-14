#!/bin/sh
# Перевірка packaging/linux/install-helper.sh без sudo і без змін у системі:
# у пісочниці bubblewrap (власний простір імен користувачів, uid 0 усередині,
# корінь — tmpfs, системні /usr/bin, /usr/lib* — лише для читання). Теки, які
# створює пісочниця (/, /usr, /usr/libexec), належать root простору імен, тож
# перевірка ланцюжка власників працює так само, як на справжній системі.
#
#   scripts/test-install-helper.sh [тека-з-luna-net-helper-та-install-helper.sh]
#
# За замовчуванням бере dist/luna-<версія>-linux-x86_64 (після release-linux.sh).
# Перевіряє: власника root:root і права 0755, cap_net_bind_service, позитивну
# перевірку довіри самим помічником (з привілеями він запускається й доходить до
# перевірки інтерфейсу), ідемпотентність, відновлення після перерваного
# встановлення (залишки тимчасових тек, відсутній робочий шлях) і --remove.

set -eu
ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
SRC=${1:-}
if [ -z "$SRC" ]; then
    SRC=$(ls -d "$ROOT"/dist/luna-*-linux-x86_64 2>/dev/null | head -n 1)
fi
[ -n "$SRC" ] && [ -f "$SRC/luna-net-helper" ] && [ -f "$SRC/install-helper.sh" ] || {
    echo "test-install-helper: немає теки релізу з luna-net-helper та install-helper.sh" >&2
    exit 2
}
command -v bwrap >/dev/null 2>&1 || {
    echo "test-install-helper: немає bwrap — пропущено"
    exit 0
}

set -- --unshare-user --uid 0 --gid 0 --unshare-pid --unshare-net \
    --cap-add CAP_SETFCAP --cap-add CAP_CHOWN --cap-add CAP_FOWNER --cap-add CAP_DAC_OVERRIDE \
    --tmpfs / --perms 0755 --dir /usr --perms 0755 --dir /usr/libexec \
    --ro-bind /usr/bin /usr/bin --ro-bind /usr/sbin /usr/sbin \
    --ro-bind /usr/lib /usr/lib --ro-bind /usr/lib64 /usr/lib64 \
    --symlink usr/bin /bin --symlink usr/sbin /sbin --symlink usr/lib /lib --symlink usr/lib64 /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp --tmpfs /run \
    --ro-bind "$SRC" /src

bwrap "$@" /bin/sh -eu -c '
fail() { echo "ПОМИЛКА: $*" >&2; exit 1; }
D=/usr/libexec/luna
state() { stat -c "%u:%g %a %n" $D $D/* | sort; getcap $D/luna-net-helper 2>/dev/null || true; }

echo "== 1. встановлення"
sh /src/install-helper.sh >/dev/null
[ "$(stat -c "%u:%g %a" $D)" = "0:0 755" ] || fail "тека: $(stat -c "%u:%g %a" $D)"
for f in luna-net-helper install-helper.sh; do
    [ "$(stat -c "%u:%g %a" $D/$f)" = "0:0 755" ] || fail "$f: $(stat -c "%u:%g %a" $D/$f)"
done
getcap $D/luna-net-helper | grep -q cap_net_bind_service || fail "немає cap_net_bind_service"
echo "   власник root:root, права 0755, $(getcap $D/luna-net-helper)"

echo "== 2. помічник довіряє собі (з привілеями) і доходить до перевірки інтерфейсу"
out=$($D/luna-net-helper dhcp lo 10.0.0.1 || true)
case $out in
    "error not-ap"*) echo "   $out" ;;
    *) fail "очікувалось error not-ap, отримано: $out" ;;
esac

echo "== 3. копія поза системною текою з привілеями відмовляється працювати"
cp /src/luna-net-helper /tmp/luna-net-helper && chmod 755 /tmp/luna-net-helper
out=$(/tmp/luna-net-helper dhcp lo 10.0.0.1 || true)
case $out in
    "error untrusted"*) echo "   $out" ;;
    *) fail "очікувалось error untrusted, отримано: $out" ;;
esac

echo "== 4. повторний запуск (ідемпотентність)"
before=$(state)
sh /src/install-helper.sh >/dev/null
sh $D/install-helper.sh >/dev/null
[ "$(state)" = "$before" ] || fail "стан після повторного встановлення змінився"
[ -z "$(ls -A /usr/libexec | grep -v "^luna$")" ] || fail "лишилися тимчасові теки: $(ls -A /usr/libexec)"
echo "   стан однаковий, тимчасових тек немає"

echo "== 5. відновлення після перерваного встановлення"
# a) перервано до підміни: є недороблена тимчасова тека з «чужим» файлом
mkdir -m 0700 /usr/libexec/.luna-new.4242 && echo junk > /usr/libexec/.luna-new.4242/luna-net-helper
# b) перервано між двома перейменуваннями: робочого шляху немає, стара версія відкладена
mv $D /usr/libexec/.luna-old.4243
[ ! -e $D ] || fail "робочий шлях мав зникнути"
out=$(/tmp/luna-net-helper dhcp lo 10.0.0.1 || true)
case $out in "error untrusted"*) ;; *) fail "без помічника мала бути відмова: $out" ;; esac
sh /src/install-helper.sh >/dev/null
[ "$(ls -A /usr/libexec)" = "luna" ] || fail "залишки не прибрано: $(ls -A /usr/libexec)"
[ "$(state)" = "$before" ] || fail "після відновлення стан інший"
echo "   залишки прибрано, помічник відновлено"

echo "== 6. видалення"
sh $D/install-helper.sh --remove >/dev/null
[ -z "$(ls -A /usr/libexec)" ] || fail "після --remove лишилось: $(ls -A /usr/libexec)"
sh /src/install-helper.sh --remove >/dev/null || fail "повторне --remove має бути безпечним"
echo "   видалено; повторне --remove безпечне"

echo "test-install-helper: гаразд"
'
