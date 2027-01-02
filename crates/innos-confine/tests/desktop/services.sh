#!/bin/bash
# Lets a store app's service run, attacks the computer from it, updates it, restarts everything and removes it. PACKAGE=1 makes it a Debian package. usage: services.sh [keep]
before="PACKAGE=${PACKAGE:-}"'
mkdir -p /root/store /etc/systemd/system/innos.service.d; cd /root/store
make() { if [ "$PACKAGE" ]; then package $1; else image $1; fi; }
package() { install -D -m 755 /root/innos/client.py /root/box/usr/lib/acme/acme; install -D -m 755 /root/innos/acmed.py /root/box/usr/bin/acmed; echo $1 > /root/box/usr/lib/acme/version; mkdir -p /root/box/DEBIAN
    printf "Package: acme\\nVersion: $1\\nArchitecture: arm64\\nMaintainer: Acme <acme@example.com>\\nDescription: Notes\\n" > /root/box/DEBIAN/control; dpkg-deb --root-owner-group -b /root/box $1.deb >/dev/null; }
image() { install -D -m 755 /root/innos/client.py /root/AppDir/AppRun; install -D -m 755 /root/innos/acmed.py /root/AppDir/usr/bin/acmed; echo "# $1" >> /root/AppDir/AppRun; rm -f /root/app.sqfs
    mksquashfs /root/AppDir /root/app.sqfs -quiet -comp zstd -root-owned >/dev/null; cat /root/runtime /root/app.sqfs > $1.AppImage; }
make 1.0; make 2.0; echo 1.0 > version
echo "{\"program\": \"usr/bin/acmed\", \"powers\": [\"background\"]}" > 1.0.service
echo "{\"program\": \"usr/bin/acmed\", \"powers\": [\"background\", \"network\"]}" > 2.0.service
printf "[Service]\\nEnvironment=INNOS_API_URL=http://localhost:3900\\n" > /etc/systemd/system/innos.service.d/store.conf
printf "#!/bin/sh\\n[ \"\$1\" != --default-arch ] || echo aarch64\\n" > /usr/local/bin/flatpak; chmod 755 /usr/local/bin/flatpak
ln -sf ../run/systemd/resolve/stub-resolv.conf /etc/resolv.conf; apt-get update -qq; DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends polkitd >/dev/null 2>&1; systemctl reload dbus
systemd-run -q --unit store-site python3 /root/innos/catalog.py /root/store
systemd-run -q --unit victim python3 -c "import socket, time; s = socket.socket(socket.AF_UNIX); s.bind(\"\\0victim\"); s.listen(); time.sleep(1e6)"'
. "$(dirname "$0")/start.sh"
api() { in_vm "cd /root/innos; python3 api.py $*" 2>&1; }
app=/api/linux/com.acme.notes unit=innos-service-com.acme.notes folder=/var/lib/innos/app-services/com.acme.notes
install() { api POST $app "'{\"name\":\"Acme Notes\",\"download\":true}'" >/dev/null; }
said() { in_vm 'journalctl -b --no-pager -o cat | grep -a "^Acme says" | tail -1'; }
active() { in_vm "systemctl is-active $unit" || true; }
status() { api GET /api/linux/services | python3 -c 'import json, sys; print(*("on" * s["on"] + " waiting" * s["waiting"] + " running" * s["running"] or "off" for s in json.load(sys.stdin)))'; }
try() { in_vm "python3 -c 'import socket, sys; s = socket.socket(socket.AF_UNIX); s.connect(\"/run/innos-services/com.acme.notes/acmed.sock\"); s.sendall(b\"$*\"); print(s.makefile().read(), end=\"\")'"; }
refused() { for t in "$@"; do is "it's refused: $t" "$(try "$t" | cut -c1-$((${#t} + 5)))" "$t: no,"; done; }
is_try() { is "$1" "$(try "$2")" "$3"; }
open() { screen wait=1 "click=$1" wait=5; }
permissions() { screen click=1054,278 wait=4 move=300,500 scroll=20 wait=1 click=320,410 wait=2; }
asked() { now=$(windows); is "$1" "$((now - before_asking)) $2" "$3"; before_asking=$now; }
right="correct horse battery" before_asking=0
# The app on the home screen of an administrator and of anyone else, and buttons in Settings.
icon=557,445 standard_icon=1054,278 turn=1002,292 sure=812,431 close=1039,84

install; api settle >/dev/null
is "installing it runs nothing" "$(status) $(active)" "off inactive"
is "innos only takes a yes from the person's own desktop" "$(api POST $app/service "'{\"password\":\"$right\",\"powers\":[\"background\"]}'")" '/api/linux/com.acme.notes/service: 403 {"error":"forbidden"}'
open $icon; screen type=wrong key=ret wait=2 "shot=$work/20-service.png"
asked "a wrong password doesn't start it" "$(status) $(active)" "1 off inactive"
screen click=713,506 wait=5
is "after a no, the app opens without it" "$(said) $(status)" "Acme says: no service, No such file or directory off"
open $icon
asked "and doesn't ask again" "$(status)" "0 off"
permissions; screen click=$turn wait=1 type=wrong key=ret wait=2
is "Settings checks the password too" "$(status)" "off"
is "in the desktop's own prompt" "$(in_vm 'journalctl -b --no-pager -o cat | grep -ac "asking for the password"' || true)" 1
screen "shot=$work/21-service-settings.png" key=esc wait=1 click=$turn wait=1
is "which can be cancelled, and asked for again" "$(status) $(in_vm 'journalctl -b --no-pager -o cat | grep -ac "asking for the password"' || true)" "off 2"
screen "type=$right" key=ret wait=3 "shot=$work/21-service-on.png"
is "with the right one, it runs" "$(status) $(active)" "on running active"

is_try "as a user of its own" user "user: True []"
is_try "with its own label" label "label: innos.service.com.acme.notes (enforce)"
is_try "and nothing root can do" capabilities "capabilities: 0000000000000000"
is_try "it sees only its own processes" others "others: True"
is_try "and no disks" disks "disks: []"
refused homes state root sudo namespace mount seat wayland bus abstract ssh nearby system tun table flush steal forward module raw netns
screen click=$close wait=1; open $icon
is "its app reaches it, but can't write there" "$(said)" "Acme says: hello 1"
is "another app can't" "$(in_vm 'innos-confine --user sam --id org.example.Other /usr/bin/ls /run/innos/service 2>&1 | grep -c "No such file"')" 1
is "nor can the person" "$(in_vm "runuser -u sam -- ls /run/innos-services $folder/data 2>&1 | grep -c denied")" 2
try crash >/dev/null; sleep 4
is_try "it's started again, with its data" hello "hello 2"

api POST /api/people "'{\"role\":\"admin\",\"username\":\"alex\",\"password\":\"battery staple horse\",\"confirm\":\"$right\"}'" >/dev/null; in_vm 'cd /root/innos; python3 role.py standard; echo 2.0 > /root/store/version'
in_vm 'cd /root/innos; python3 -c "
from signin import ask
token = ask(\"/api/login\", {\"username\": \"alex\", \"password\": \"battery staple horse\"})[\"token\"]
ask(\"/api/linux/check\", token=token)
import time; time.sleep(1)
ask(\"/api/linux/com.acme.notes/update\", token=token)"'; sleep 1; api settle >/dev/null
is "an update that wants more turns it off" "$(status) $(active)" "on waiting inactive"
open $standard_icon; screen type=sam key=tab "type=$right" key=ret wait=2 "shot=$work/22-service-more.png"
asked "someone who isn't an administrator can't allow it" "$(status)" "1 on waiting"
screen click=560,397 key=ctrl+a type=alex key=tab "type=battery staple horse" key=ret wait=4
is "an administrator's account can" "$(status) $(said)" "on running Acme says: hello 3"
is_try "it gets that power and no other" capabilities "capabilities: 0000000000001000"
is_try "it can make an interface and routes" tun "tun: worked"
is_try "and firewall rules" table "table: worked"
is_try "and change DNS" dns "dns: worked"
refused homes state root sudo namespace mount seat wayland abstract system steal forward module raw netns systemd
screen wait=1 click=$standard_icon wait=1.5; tables=$(in_vm 'nft list tables | grep -c innos_app')
refused untable unchain slip
is_try "clearing every rule leaves the ones for apps" flush "flush: worked"
is "they're all still there" "$tables $(in_vm 'nft list tables | grep -c innos_app; nft list tables | grep -c acme' | xargs)" "2 2 0"
refused ssh nearby
is "without its rules, it stops" "$(in_vm "pid=\$(systemctl show -P MainPID $unit); kill -9 \$(pgrep -P \$pid nft); sleep 0.5; pgrep -fc '[/]usr/bin/acmed'" || true)" 0
sleep 3; is "and starts over with new ones" "$(active) $(in_vm 'nft list tables | grep -c innos_app')" "active 1"

in_vm 'cd /root/innos; python3 role.py admin'; sleep 2; permissions; screen "shot=$work/23-service-settings.png" click=$turn wait=1.5 click=$sure wait=2
is "turning it off stops it" "$(status) $(active) $(in_vm "pgrep -fc '[/]usr/bin/acmed'" || true)" "off inactive 0"
screen click=$close wait=1; open $icon
asked "nobody is asked again, and the app opens" "$(said)" "0 Acme says: no service, No such file or directory"
permissions; screen click=$turn wait=1 "type=$right" key=ret wait=3
is "it can be turned on again" "$(status)" "on running"
screen click=$turn wait=1.5 click=$sure wait=2
is "and off right after" "$(status)" "off"
screen click=$turn wait=1 "type=$right" key=ret wait=3
in_vm 'systemctl enable -q innos; systemctl reboot' || true; sleep 5; for _ in $(seq 60); do in_vm true 2>/dev/null && break; sleep 1; done; sleep 5
is "it's back after a restart, before anyone signs in" "$(active) $(try hello) $(in_vm 'pgrep -u sam -fc innos-desktop' || true)" "active hello 6 0"
api DELETE $app >/dev/null; api settle >/dev/null
is "removing the app removes everything" "$(in_vm "systemctl is-active $unit; ls -d $folder /run/innos-services/com.acme.notes /etc/systemd/system/$unit 2>/dev/null | wc -l; getent passwd 60600 | wc -l; nft list tables | grep -c innos_app" | xargs)" "inactive 0 0 0"
finish "${1:-}"
