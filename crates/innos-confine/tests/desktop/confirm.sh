#!/bin/bash
# Asks for the password the way Settings and apps do. Look at the pictures too, in target/desktop-vm. usage: confirm.sh [keep]
. "$(dirname "$0")/start.sh"
asked() { in_vm 'journalctl -b --no-pager -o cat | grep -ac "asking for the password"' || true; }
listening() { in_vm 'journalctl -b --no-pager -o cat | grep -ac "listening for phones"' || true; }
screen wait=2 click=1054,278 wait=5 click=300,418 wait=1.5 click=1000,128 wait=1.5 "shot=$work/13-pair.png"
is "pairing a phone asks for the password" "$(asked) $(listening)" "1 0"
screen "type=correct horse battery" key=ret wait=2 "shot=$work/14-code.png"
is "before there's a code" "$(listening)" 1

screen click=1040,84 wait=1 click=225,278 wait=5 click=236,252 wait=1.5 double=450,174 wait=5
label=$(in_vm 'cat /proc/$(pgrep -of "[/]AppRun")/attr/current | cut -d" " -f1')
bus="runuser -u sam -- aa-exec -p $label -- busctl --address=unix:path=/run/user/1000/bus --timeout=40 call com.innatical.os /com/innatical/os com.innatical.os.Confirm Ask s"
ask() { in_vm "$bus 'Show the recovery codes?'" >"$work/said-$port" 2>&1 & asking=$!; sleep 1.5; }
hear() { wait "$asking" || true; said=$(tr -d '\r' <"$work/said-$port"); }
ask
is "an app can ask, under its own name" "$(in_vm 'journalctl -b --no-pager -o cat | grep -a "asking for the password" | tail -1 | grep -ac Acme')" 1
screen wait=1 "shot=$work/15-confirm.png" type=wrong key=ret wait=3 "shot=$work/16-wrong.png" "type=correct horse battery" key=ret
hear; is "it hears that the password was right" "$said" "b true"
ask
screen wait=1 key=esc
hear; is "and that the person cancelled" "$said" "b false"
ask
hear; is "then it has to wait" "$said $(asked)" "Call failed: Another question is open, or the person just turned one down. Try again later. 3"
sleep 2; ask
in_vm 'pkill -x busctl'; hear
ask
hear; is "leaving closes the question, and counts as no" "${said%%:*} $(asked)" "Call failed 4"
screen wait=1 "shot=$work/17-left.png"
finish "${1:-}"
