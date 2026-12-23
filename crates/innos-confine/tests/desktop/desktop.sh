#!/bin/bash
# Opens an AppImage from Files on the real desktop and answers its questions with the mouse. Screenshots go in
# target/desktop-vm. usage: desktop.sh [keep], which leaves the VM running
. "$(dirname "$0")/start.sh"
said() { in_vm "journalctl -b --no-pager -o json | grep -a innos.app.x- | python3 -c 'import json, sys; m = [json.loads(l) for l in sys.stdin]; print(*[x[\"MESSAGE\"] for x in m if x[\"SYSLOG_IDENTIFIER\"].startswith(\"innos.app\") and x[\"MESSAGE\"].startswith((\"Doc\", \"Down\"))], sep=\"; \")'"; }
documents=640,315 downloads=640,361 refuse=713,490 allow=815,490
screen wait=2 click=225,308 wait=2.5 click=160,252 wait=1.5 double=450,174 wait=5 "shot=$work/1-app.png"
is "an AppImage opens from Files" "$(running)" 1
is "as an app of its own" "$(in_vm 'cat /proc/$(pgrep -f "[/]AppRun")/attr/current | cut -c1-12')" innos.app.x-
screen "click=$documents" wait=1.5 "shot=$work/2-question.png" key=ret wait=0.5
is "it's paused on a question" "$(windows) $(said)" "1 "
screen "click=$allow" wait=1
is "yes lets it in" "$(said)" "Documents: taxes.txt"
screen "click=$documents" wait=1
is "and is remembered" "$(windows) $(said)" "1 Documents: taxes.txt; Documents: taxes.txt"
screen "click=$downloads" "move=$allow" wait=0.3 "click=$allow" wait=1
is "a click that was already on its way doesn't answer" "$(windows) $(answers)" '2 {"Documents":true}'
screen "move=$refuse" wait=0.3 "click=$refuse" wait=1 "shot=$work/3-refused.png"
is "no keeps it out" "$(said | sed 's/.*; //') $(answers)" 'Downloads: No such file or directory {"Documents":true,"Downloads":false}'
in_vm 'pkill -f "[/]AppRun"; rm -rf /var/lib/innos/permissions/1000' || true
screen wait=1.5 double=450,174 wait=4 "click=$documents" "move=$allow" wait=3 "click=$allow" wait=1 "shot=$work/4-still.png"
is "a pointer that hasn't moved still answers" "$(answers)" '{"Documents":true}'
screen "click=$downloads" wait=1.5
in_vm 'pkill -f "[/]AppRun"' || true
screen wait=1.5 "shot=$work/5-gone.png"
is "when the app goes, so does its question" "$(in_vm 'pgrep -xc innos-confine; journalctl -b --no-pager -o cat | grep -ac "an app ended"' | tr '\n' ' ')$(answers)" '0 2 {"Documents":true}'
screen double=450,174 wait=4
is "it opens again" "$(running)" 1
in_vm 'systemctl stop innos-desktop@sam; sleep 2'
is "signing out ends it, and leaves nothing" "$(running) $(in_vm 'pgrep -xc innos-confine; nft list tables | grep -c innos_app; find /sys/fs/cgroup -name "innos-app-*" | wc -l' | tr '\n' ' ')" "0 0 0 0 "
finish "${1:-}"
