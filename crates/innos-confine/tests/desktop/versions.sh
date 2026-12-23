#!/bin/bash
# Opens a new version of an app nobody vouches for, and says it's the same app. usage: versions.sh [keep]
before='cd /home/sam/Downloads; mv Acme.AppImage Acme-1.0.AppImage; for v in 1.1 1.2; do cp Acme-1.0.AppImage Acme-$v.AppImage; echo $v >> Acme-$v.AppImage; done; chown sam:sam *'
. "$(dirname "$0")/start.sh"
apps() { in_vm 'cd /var/lib/innos/permissions/1000; grep -ho "Acme-.*AppImage" *.json | sort | xargs; ls /var/lib/innos/spaces/1000 | wc -l'; }
quit() { in_vm 'pkill -f "[/]AppRun"' || true; sleep 1.5; }
allow=815,490 refuse=713,490
screen wait=2 click=225,308 wait=2.5 click=160,252 wait=1.5 double=450,174 wait=5 click=640,315 wait=1.5 "move=$allow" wait=1 "click=$allow" wait=1
is "the first version is allowed a folder" "$(apps) $(answers)" $'Acme-1.0.AppImage\n1 {"Documents":true}'
quit; screen double=450,218 wait=4 "shot=$work/13-same.png"
is "a new one waits to hear if it's the same app" "$(running)" 0
screen click=1000,640 wait=0.5 move=815,500 wait=1 click=815,500 wait=5
is "yes gives it what the last one had" "$(running) $(apps) $(answers)" $'1 Acme-1.1.AppImage\n1 {"Documents":true}'
quit; screen double=450,262 wait=4 move=713,500 wait=1 click=713,500 wait=5 "shot=$work/14-separate.png"
is "no starts it with nothing" "$(running) $(apps) $(answers | sort | xargs -0)" $'1 Acme-1.1.AppImage Acme-1.2.AppImage\n2 {"Documents":true}\n{}'
quit; screen double=450,262 wait=5
is "and it isn't asked again" "$(running) $(windows)" "1 3"
finish "${1:-}"
