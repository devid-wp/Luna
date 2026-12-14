#!/bin/sh
# Запуск із кореня проєкту. Усі інтерфейси та DHCP ізольовані від системи.
set -eu
cargo build --offline -p luna-network --bin luna-net-helper
test_bin=$(cargo test --offline -p luna-server --test clients --no-run --message-format=json |
    python3 -c 'import json,sys; print(next(m["executable"] for m in map(json.loads,sys.stdin) if m.get("executable") and m["target"]["name"]=="clients"))')
unshare -rnm sh -eu -c '
mount -t tmpfs none /run
mount -t tmpfs none /var/lib
mkdir -p /run/netns /run/dhcpcd /var/lib/dhcpcd
touch /run/netns/student
unshare --net=/run/netns/student true
ip link set lo up
ip link add teacher type veth peer name pupil
ip link set pupil netns student
ip link set teacher up
ip addr add 10.77.0.1/24 dev teacher
student() { nsenter --net=/run/netns/student -- "$@"; }
student ip link set lo up
student ip link set pupil up
mkfifo /run/in /run/out
LUNA_NET_TEST_ANY_IFACE=1 target/debug/luna-net-helper dhcp teacher 10.77.0.1 < /run/in > /run/out &
helper=$!
exec 3>/run/in 4</run/out
read -r state <&4
echo "$state"
test "$state" = ready
student dhcpcd -4 -f /dev/null -C resolv.conf --noipv4ll -t 15 -1 pupil
read -r event <&4
echo "$event"
test "${event%% *}" = bound
# Після DHCP забороняємо UDP для учня, залишаючи TCP доступним.
student ip rule add priority 100 ipproto udp unreachable
timeout 15 "$1" --ignored --exact isolated_student --nocapture
exec 3>&-
wait "$helper"
' sh "$test_bin"
