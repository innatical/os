#!/bin/bash
# Changes what a running app may do from Settings. usage: settings.sh [keep]
before='mkdir -p /home/sam/Pictures; touch /home/sam/Pictures/cat.png; chown -R sam:sam /home/sam/Pictures'
. "$(dirname "$0")/start.sh"
said() { in_vm 'journalctl -b --no-pager -o cat | grep -a "^Documents: \|^Held: " | tail -1'; }
folders() { in_vm 'grep -o " /home/sam/[A-Z][a-z]* .*" /proc/$(pgrep -of "[/]AppRun")/mountinfo | grep -v autofs | cut -d" " -f2 | xargs'; }
nearby() { in_vm 'nft list ruleset | grep -c "daddr @nearby4 reject"' || true; }
allow=815,490 app=769,753 settings=813,753
screen wait=2 click=225,308 wait=2.5 click=160,252 wait=1.5 double=450,174 wait=5 click=640,315 wait=1.5 "move=$allow" wait=1 "click=$allow" wait=1 \
    click=640,407 wait=1.5 "move=$allow" wait=1 "click=$allow" wait=1 click=1186,84 wait=1.5
is "an app uses two folders" "$(answers) $(folders)" '{"Documents":true,"Pictures":true} /home/sam/Documents /home/sam/Pictures'
screen click=1054,308 wait=3 move=180,500 scroll=20 wait=1 click=182,596 wait=2 click=500,150 wait=1.5 click=797,238 wait=0.7 click=775,369 wait=1.5 "shot=$work/10-settings.png"
is "turning one off takes it away" "$(answers) $(folders)" '{"Documents":false,"Pictures":true} /home/sam/Pictures'
screen click=797,622 wait=0.7 click=757,666 wait=1.5
is "turning on nearby devices works at once" "$(nearby)" 0
screen click=797,622 wait=0.7 click=775,709 wait=1.5
is "and so does turning it off" "$(nearby)" 1
screen "click=$app" wait=1 click=640,315 wait=1.5
is "the app sees no folder any more" "$(said)" "Documents: No such file or directory"
screen "click=$settings" wait=1 click=797,238 wait=0.7 click=751,283 wait=1.5 "click=$app" wait=1 click=640,315 wait=2 "move=$allow" wait=1 "click=$allow" wait=1.5
is "set to ask, it asks again" "$(windows) $(said)" "3 Documents: taxes.txt"
screen "click=$settings" wait=1 click=797,394 wait=0.7 click=775,525 wait=2 "shot=$work/11-kept.png" "click=$app" wait=1 click=640,407 wait=1
is "what it holds open stays" "$(said) $(folders)" "Held: cat.png /home/sam/Documents"
screen "click=$settings" wait=1 click=792,168 wait=2
is "until it's closed from there" "$(running) $(in_vm 'pgrep -xc innos-confine' || true)" "0 0"
screen click=832,687 wait=1.5 "shot=$work/12-forgotten.png"
is "forgetting it clears the answers" "$(answers)" ""
finish "${1:-}"
