#!/bin/bash
# Runs a real Electron app and a real Chromium confined, and saves files from them. Downloads about 370 MB once.
# usage: apps.sh [keep]
. "$(dirname "$0")/start.sh"
get() {
    local to="$work/apps/$1"
    mkdir -p "$work/apps"
    [ -f "$to" ] || curl -fsSL -o "$to" "https://github.com/$3"
    echo "$2  $to" | shasum -a 256 -c --quiet
}
get drawio.AppImage 8bc90d49bb228c7deaf8400f8ee67b711b7593fecacd379ed58fe88c7f014250 jgraph/drawio-desktop/releases/download/v33.0.6/drawio-arm64-33.0.6.AppImage
get chromium.AppImage 33da1fcc0c0322877e67d8e97a294e5d4d0fd766987923b2d3d09821e4d54443 \
    ungoogled-software/ungoogled-chromium-portablelinux/releases/download/159.0.8154.112-1/ungoogled-chromium-159.0.8154.112-1-arm64.AppImage
scp "${to[@]}" -P "$port" "$work/apps/"*.AppImage root@127.0.0.1:/home/sam/Downloads/
# Whether every page is in namespaces of its own, under the app's label, with a filter besides ours.
pages() { in_vm 'cd /proc; b=$(pgrep -of "[/]'"$1"'"); for p in $(pgrep -f "[t]ype=renderer"); do
    [ "$(cut -c1-10 $p/attr/current)" = innos.app. ] || echo unlabelled; [ "$(sed -n "s/Seccomp_filters:.//p" $p/status)" = 2 ] || echo unfiltered
    for n in user pid net; do [ "$(readlink $p/ns/$n)" != "$(readlink $b/ns/$n)" ] || echo "shares $n"; done; echo page; done | sort -u'; }
flags() { in_vm 'tr "\0" "\n" < /proc/$(pgrep -of "[/]'"$1"'")/cmdline | grep -c no-sandbox' || true; }

screen wait=2 click=225,308 wait=2.5 click=160,252 wait=2 double=450,218 wait=13 key=ctrl+l wait=0.3 type=example.com key=ret wait=3 "shot=$work/6-chromium.png"
is "Chromium runs with its own sandbox" "$(pages chrome) $(flags chrome)" "page 0"
screen key=ctrl+s wait=2 click=713,517 wait=2.5 click=256,210 wait=1 click=1047,671 wait=3
is "a file saved from it is where the person put it" "$(in_vm 'ls /home/sam | grep Domain; find /var/lib/innos/spaces -name "*Domain*"')" "Example Domain.html"
is "though it was refused Downloads" "$(answers)" '{"Downloads":false}'
is "GitHub says it's really theirs" "$(in_vm 'grep -h -A3 publisher /var/lib/innos/permissions/1000/github-*.json | tr -d " \n"')" '"publisher":{"name":"github.com/ungoogled-software/ungoogled-chromium-portablelinux","vouched":true},'
is "it unpacks to disk, not memory" "$(in_vm 'du -sm /var/tmp/innos-app-* | awk "{print (\$1 > 500)}"')" 1
screen click=1132,56 wait=2 double=450,262 wait=14 "shot=$work/7-electron.png"
is "an Electron app runs with its own sandbox" "$(pages drawio) $(flags drawio)" "page 0"
screen key=ctrl+s wait=3 click=277,271 wait=1 click=1047,686 wait=3 "shot=$work/8-saved.png"
is "saving in Documents needs no permission for the rest" "$(in_vm 'ls /home/sam/Documents | grep drawio') $(answers | sort -r | tr "\n" " ")" 'Untitled Diagram.drawio {} {"Downloads":false} '
is "it sees the file it was given, and not the other app's" "$(in_vm 'nsenter -t $(pgrep -of "[/]drawio") -m -S 1000 -G 1000 find /run/user/1000/doc -type f -printf "%f\n"')" "Untitled Diagram.drawio"
screen click=1210,64 wait=2
is "closing them leaves nothing" "$(running) $(in_vm 'pgrep -xc innos-confine; ls -A /run/user/1000/.flatpak /var/tmp | grep -c innos-app; nft list tables | grep -c innos_app' | tr '\n' ' ')" "0 0 0 0 "
finish "${1:-}"
