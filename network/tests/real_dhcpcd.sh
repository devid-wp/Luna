#!/bin/sh
# Перевірка DHCP Luna справжнім клієнтом dhcpcd. Запускається тестом
# real_dhcpcd.rs у власних просторах імен (unshare -rnm): без root, без
# впливу на мережу комп'ютера. Аргумент — шлях до luna-net-helper (debug).
set -e
HELPER="$1"
mount -t tmpfs none /run
mount -t tmpfs none /var/lib
mkdir -p /run/dhcpcd /var/lib/dhcpcd /run/t
# Фонові dhcpcd не повинні пережити перевірку.
trap 'for f in /run/dhcpcd/*.pid; do [ -f "$f" ] && kill "$(cat "$f")" 2>/dev/null; done; true' EXIT
ip link set lo up
ip link add br0 type bridge
ip link set br0 up
ip addr add 10.77.0.1/24 dev br0
for c in a b; do
  ip link add "p$c" type veth peer name "c$c"
  ip link set "p$c" master br0
  ip link set "p$c" up
  ip link set "c$c" address "02:00:00:00:00:0$( [ $c = a ] && echo 1 || echo 2)"
  ip link set "c$c" up
done
mkfifo /run/t/in
LUNA_NET_TEST_ANY_IFACE=1 "$HELPER" dhcp br0 10.77.0.1 5 < /run/t/in > /run/t/out 2>/run/t/err &
HP=$!
exec 3>/run/t/in
i=0; until grep -q . /run/t/out; do i=$((i+1)); [ $i -gt 50 ] && break; sleep 0.1; done
echo "helper: $(head -1 /run/t/out)"
DH="dhcpcd -4 -f /dev/null -C resolv.conf --noipv4ll -t 20"
addr() { ip -4 -o addr show dev "$1" | awk '{print $4}'; }
$DH -1 -j /run/t/a.log ca >/dev/null 2>&1 || echo "dhcpcd a rc=$?"
$DH -1 -j /run/t/b.log cb >/dev/null 2>&1 || echo "dhcpcd b rc=$?"
echo "a: $(addr ca)"
echo "b: $(addr cb)"
echo "route-a: $(ip -4 route show dev ca | grep -c default) default"
# Повторне підключення: dhcpcd пам'ятає оренду (INIT-REBOOT) — та сама адреса.
ip addr flush dev ca
$DH -1 -j /run/t/a2.log ca >/dev/null 2>&1 || echo "dhcpcd a2 rc=$?"
echo "a-again: $(addr ca)"
grep -hoE "(rebinding|requesting|offered|leased|NAK)[^:]*" /run/t/a2.log | head -3 | sed 's/^/a2-log: /'
# Демон: повторне отримання збереженої оренди, потім RELEASE.
ip addr flush dev cb
$DH -b -j /run/t/b2.log cb >/dev/null 2>&1
i=0; until [ -n "$(addr cb)" ]; do i=$((i+1)); [ $i -gt 100 ] && break; sleep 0.1; done
echo "b-daemon: $(addr cb)"
sleep 1
dhcpcd -4 -f /dev/null -k cb >/dev/null 2>&1 || echo "release rc=$?"; sleep 1
echo "b-released: '$(addr cb)'"
exec 3>&-
wait $HP; echo "helper-exit: $?"
cat /run/t/out | sed 's/^/out: /'
cat /run/t/err
