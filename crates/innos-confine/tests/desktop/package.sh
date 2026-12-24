#!/bin/bash
# Installs, opens, updates and removes an app the store lists as a Debian package. usage: package.sh [keep]
before='
mkdir -p /root/store /etc/systemd/system/innos.service.d; cd /root/store
for version in 1.0 2.0; do
    rm -rf box; mkdir -p box/DEBIAN box/usr/lib/acme box/usr/bin box/usr/share/acme box/opt/acme box/etc
    printf "Package: acme\\nVersion: $version\\nArchitecture: arm64\\nMaintainer: Acme <acme@example.com>\\nDescription: Notes\\n" > box/DEBIAN/control
    printf "#!/bin/sh\\ntouch /root/ran\\n" > box/DEBIAN/postinst; chmod 755 box/DEBIAN/postinst
    install -m 4755 /root/innos/app.py box/usr/lib/acme/acme; ln -s ../lib/acme/acme box/usr/bin/acme
    echo theirs > box/usr/bin/env; echo $version > box/usr/share/acme/version; echo $version > box/opt/acme/version; echo theirs > box/etc/acme
    dpkg-deb --root-owner-group -b box $version.deb >/dev/null
done
echo 1.0 > version
printf "[Service]\\nEnvironment=INNOS_API_URL=http://localhost:3900\\n" > /etc/systemd/system/innos.service.d/store.conf
printf "#!/bin/sh\\n[ \"\$1\" != --default-arch ] || echo aarch64\\n" > /usr/local/bin/flatpak; chmod 755 /usr/local/bin/flatpak
systemd-run -q --unit store-site python3 /root/innos/catalog.py /root/store'
. "$(dirname "$0")/start.sh"
api() { in_vm "cd /root/innos; python3 api.py $*"; }
app=/api/linux/com.acme.notes
install() { api POST $app "'{\"name\":\"Acme Notes\",\"download\":true}'" >/dev/null; }
kept() { in_vm 'cd /var/lib/innos; ls programs | wc -l; ls downloads | wc -l; ls /var/lib/innos-apps | xargs' | xargs; }
find_it='p=$(pgrep -of "[/]usr/lib/acme/acme")'
label() { in_vm "$find_it; cut -d' ' -f1 /proc/\$p/attr/current" || true; }
sees() { in_vm "$find_it; cd /proc/\$p/root; $1" | xargs || true; }
copies() { in_vm 'pgrep -fc "[/]usr/lib/acme/acme"' || true; }
quit() { in_vm 'pkill -f "[/]usr/lib/acme/acme"' || true; sleep 1.5; }
sam='runuser -u sam -- env XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus'

in_vm 'touch /root/store/misnamed'; install
is "a package without the program that's listed isn't installed" "$(api settle | grep -c .) $(kept)" "1 0 0"
in_vm 'rm /root/store/misnamed'; api DELETE $app >/dev/null; api settle >/dev/null; install
is "a package installs, and only its files are kept" "$(api settle) $(kept) $(in_vm 'cd /var/lib/innos/programs/*; ls; ls files' | xargs)" "Acme Notes 1.0 1 0 com.acme.notes.json added.json files opt usr"
is "its install scripts don't run, and nothing is added to the system" "$(in_vm 'ls -d /root/ran /usr/lib/acme /opt/acme /etc/acme 2>/dev/null | wc -l; dpkg -l acme 2>/dev/null | grep -c ^ii' | xargs)" "0 0"
is "nothing in it can run as root, or be changed" "$(in_vm 'cd /var/lib/innos/programs; find . -perm /7022 ! -type l | wc -l; find . ! -user root | wc -l' | xargs)" "0 0"
screen wait=2 click=391,468 wait=5 click=640,315 wait=1.5 move=815,490 wait=1 click=815,490 wait=1 "shot=$work/16-package.png"
is "it opens from the desktop, confined and known by its ID" "$(label) $(answers)" 'innos.app.store-com.acme.notes {"Documents":true}'
is "it finds its own files where it expects them" "$(sees 'cat usr/share/acme/version opt/acme/version; readlink usr/bin/acme')" "1.0 1.0 ../lib/acme/acme"
is "but the system's own come first, and it can't change either" "$(sees 'cmp usr/bin/env /usr/bin/env && echo same; touch usr/x opt/x 2>&1 | grep -c Read-only')" "same 2"
in_vm "$sam gdbus call --session -d org.freedesktop.portal.Desktop -o /org/freedesktop/portal/desktop -m org.freedesktop.portal.OpenURI.OpenURI '' 'acme:one' '{}' >/dev/null; sleep 3"
is "a link reaches the copy that's running" "$(copies) $(in_vm 'journalctl -b --no-pager -o cat -t innos.app.store-com.acme.notes | grep -E "^Another copy" | tail -1')" "1 Another copy: acme:one"
quit
in_vm 'echo 2.0 > /root/store/version'; api POST /api/linux/check >/dev/null; sleep 1; api POST $app/update >/dev/null
is "it updates, and the old version goes" "$(api settle) $(kept)" "Acme Notes 2.0 1 0 com.acme.notes.json"
screen wait=1 click=391,468 wait=5
is "the new one opens" "$(label) $(sees 'cat usr/share/acme/version')" "innos.app.store-com.acme.notes 2.0"
quit; api DELETE $app >/dev/null; api settle >/dev/null
is "removing it leaves nothing" "$(kept)" "0 0"
finish "${1:-}"
