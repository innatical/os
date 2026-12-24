#!/bin/bash
# Installs, opens, updates and removes an app the store lists straight from its developer. usage: store.sh [keep]
before='
mkdir -p /root/store /etc/systemd/system/innos.service.d; cd /root/store
cp /home/sam/Downloads/Acme.AppImage 1.0.AppImage; cp 1.0.AppImage 2.0.AppImage; echo 2.0 >> 2.0.AppImage; echo 1.0 > version; touch slow
printf "[Service]\\nEnvironment=INNOS_API_URL=http://localhost:3900\\n" > /etc/systemd/system/innos.service.d/store.conf
printf "#!/bin/sh\\n[ \"\$1\" != --default-arch ] || echo aarch64\\n" > /usr/local/bin/flatpak; chmod 755 /usr/local/bin/flatpak
systemd-run -q --unit store-site python3 /root/innos/catalog.py /root/store'
. "$(dirname "$0")/start.sh"
api() { in_vm "cd /root/innos; python3 api.py $*"; }
app=/api/linux/com.acme.notes
install() { api POST $app "'{\"name\":\"Acme Notes\",\"download\":true}'" >/dev/null; }
kept() { in_vm 'cd /var/lib/innos; ls programs | wc -l; ls downloads | wc -l; ls /var/lib/innos-apps | xargs' | xargs; }
label() { in_vm 'cat /proc/$(pgrep -of "[/]AppRun")/attr/current | cut -d" " -f1' || true; }
quit() { in_vm 'pkill -f "[/]AppRun"' || true; sleep 1.5; }

install; sleep 1.5; api POST $app/pause >/dev/null
is "a download can be paused" "$(api settle)" "paused"
api POST $app/resume >/dev/null
is "and carries on" "$(api settle)" "Acme Notes 1.0"
is "from where it was" "$(in_vm 'journalctl -u store-site -o cat --no-pager | awk "/sent from/ {print (\$3 > 0)}" | xargs')" "0 1"
is "only the copy that runs is kept" "$(kept)" "1 0 com.acme.notes.json"
screen wait=2 click=391,468 wait=5 click=640,315 wait=1.5 "shot=$work/15-store-app.png" move=815,490 wait=1 click=815,490 wait=1
is "it opens from the desktop, confined and known by its ID" "$(label) $(answers)" 'innos.app.store-com.acme.notes {"Documents":true}'
quit
in_vm 'rm /root/store/slow; echo 2.0 > /root/store/version'; api POST /api/linux/check >/dev/null; sleep 1
is "a new version is found" "$(api GET /api/linux | python3 -c 'import json, sys; print(json.load(sys.stdin)["updates"])')" "[{'id': 'com.acme.notes', 'version': '2.0'}]"
api POST $app/update >/dev/null
is "it updates, and the old version goes" "$(api settle) $(kept)" "Acme Notes 2.0 1 0 com.acme.notes.json"
asked=$(windows); screen wait=1 click=391,468 wait=5 click=640,315 wait=1.5
is "it keeps what it was allowed, without asking" "$(label) $(($(windows) - asked)) $(answers)" 'innos.app.store-com.acme.notes 0 {"Documents":true}'
api DELETE $app >/dev/null; api settle >/dev/null
is "it can be removed while it runs" "$(kept) $(label)" "0 0 innos.app.store-com.acme.notes"
quit; in_vm 'touch /root/store/wrong'; install
is "a file that isn't the one listed isn't installed" "$(api settle) $(kept)" "The developer's site has a different file than the one the store checked. Try again later. 0 0"
is "and nobody but root can change what's installed" "$(in_vm 'stat -c "%U %a" /var/lib/innos-apps; runuser -u sam -- touch /var/lib/innos-apps/com.acme.notes.json 2>&1 | grep -c denied' | xargs)" "root 755 1"
finish "${1:-}"
