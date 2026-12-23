#!/bin/bash
# Checks that confined programs work, wait for permission and are who innos says. As root, after attack.sh.
fails=0
is() { if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1"; echo "  wanted: $3"; echo "  got:    $2"; fails=$((fails + 1)); fi; }
run() { timeout 25 innos-confine --user sam "$@" 2>&1 | grep -v "files the person picks"; }
app=/usr/local/bin/app.py documents=/home/sam/Documents
rm -rf /var/lib/innos/permissions $documents/made.txt $documents/folder /var/lib/innos/spaces/1000/org.example.*
printf '#!/bin/sh\necho "$1 $2" >> /tmp/asked\nsleep 1\n' > /root/yes; printf '#!/bin/sh\necho "$1 $2" >> /tmp/asked\nsleep 1\nexit 1\n' > /root/no; chmod +x /root/yes /root/no; rm -f /tmp/asked

is "its home lasts" "$(run --id org.example.Home $app home; run --id org.example.Home $app home)" $'home=1 starts at once\nhome=2 starts at once'
is "but isn't the person's" "$(ls /home/sam/.config-of-mine 2>&1 | grep -c 'No such')" 1
is "the web works" "$(run --id org.example.Home $app web | cut -d' ' -f1)" web=200
is "it can talk to itself" "$(run --id org.example.Home $app itself)" "itself=hello at once"
ask_it() { run --id org.example.Serve $app serve > /tmp/served & sleep 1.5; $1 python3 -c 'import socket, sys; s = socket.create_connection((sys.argv[1], 7800), 2); print(s.recv(9).decode()); s.sendall(b"thanks")' "$2" 2>&1 | tail -1 | cut -c1-12; wait; }
is "a browser here can reach it" "$(ask_it "" 127.0.0.1; cut -d' ' -f1 /tmp/served)" $'served\nserve=thanks'
is "a device nearby can't" "$(ask_it "ip netns exec nearby" 192.168.77.1)" "TimeoutError"
is "nearby devices need permission" "$(run --id org.example.Home $app nearby computer | grep -c Error)" 2
mkdir -p /var/lib/innos/permissions/1000; echo '{"answers": {"Local network": true}}' > /var/lib/innos/permissions/1000/org.example.Lan.json; echo '{"answers": {"This computer": true}}' > /var/lib/innos/permissions/1000/org.example.Here.json
is "with it, they answer" "$(run --id org.example.Lan $app nearby computer | cut -d' ' -f1)" $'nearby=hello\ncomputer=ConnectionRefusedError'
is "this computer is separate" "$(run --id org.example.Here $app computer nearby | cut -d' ' -f1)" $'computer=hello\nnearby=ConnectionRefusedError'
is "a killed supervisor takes the app along" "$(innos-confine --user sam --id org.example.Kill $app serve & sleep 1; pkill -9 -f -o org.example.Kill; sleep 1; pgrep -fc 'app.py serve')" 0
mv /usr/sbin/nft /root/nft; is "without network rules, nothing starts" "$(run --id org.example.Home $app home | cut -c1-14)" "innos-confine:"; mv /root/nft /usr/sbin/nft
is "seeing the folder doesn't ask" "$(run --id org.example.Yes --ask /root/yes $app look)" "look=True at once"
is "nobody was asked" "$(cat /tmp/asked 2>/dev/null)" ""
is "reading waits for a yes, once" "$(run --id org.example.Yes --ask /root/yes $app read list write)" $'read=secret-doc waited\nlist=[\'taxes.txt\'] at once\nwrite=wrote at once'
is "it was asked by its real name" "$(cat /tmp/asked)" "org.example.Yes Documents"
is "the file is really there, and the person's" "$(cat $documents/made.txt; stat -c %U $documents/made.txt)" "madesam"
is "a yes is remembered" "$(run --id org.example.Yes --ask /root/no $app read)" "read=secret-doc at once"
is "one folder isn't another" "$(run --id org.example.Yes --ask /root/no $app downloads | cut -d' ' -f3)" "waited"
for step in stat create write list; do rm -rf /var/lib/innos/permissions; is "a no stops $step" "$(run --id org.example.No --ask /root/no $app $step | grep -c 'Error.*waited')" 1; done
is "nothing was made" "$(ls -d $documents/folder 2>&1 | grep -c 'No such')" 1
is "a no is remembered" "$(run --id org.example.No --ask /root/yes $app read | grep -c 'Error.*at once')" 1
is "nobody to ask means no" "$(run --id org.example.Quiet $app read | grep -c Error)" 1
records=/var/lib/innos/permissions/1000; printf '#!/bin/sh\nsleep 4\nexit 1\n' > /root/slow; chmod +x /root/slow
change() { mkdir -p $records; echo "{\"answers\": $2}" > /root/record; mv /root/record $records/$1.json; }
live() { change $1 "$2"; run --id $1 --ask /root/slow $app $4 > /tmp/live & sleep 1.5; change $1 "$3"; wait; cut -d' ' -f1 /tmp/live; }
is "a running app loses what's turned off" "$(live org.example.Off '{"Documents": true, "Local network": true}' '{"Documents": false}' "read nearby pause read nearby")" $'read=secret-doc\nnearby=hello\npause=done\nread=FileNotFoundError\nnearby=ConnectionRefusedError'
is "and gains what's turned on" "$(live org.example.On '{"Documents": false}' '{"Documents": true, "Local network": true}' "read nearby pause read nearby")" $'read=FileNotFoundError\nnearby=ConnectionRefusedError\npause=done\nread=secret-doc\nnearby=hello'
is "even while it's asking for something else" "$(live org.example.Aside '{"Documents": true}' '{"Documents": false}' "read ask-aside pause read")" $'read=secret-doc\nask-aside=asking\npause=done\nread=FileNotFoundError'
is "the bus knows who it is, whatever it says" "$(run --id org.example.Acme $app who)" "who=innos.app.org.example.Acme (enforce) at once"
is "it can take its own name" "$(run --id org.example.Acme $app name)" "name=True at once"
is "what it starts is still it" "$(run --id org.example.Acme $app who-child)" "who-child=innos.app.org.example.Acme (enforce) at once"
cp $app /tmp/a.py; first=$(run /tmp/a.py who); echo >> /tmp/a.py; second=$(run /tmp/a.py who)
is "without a name, it's its contents" "$([ "$first" != "$second" ] && echo "$first" | grep -c innos.app.x-)" 1
echo secret > /root/private; chmod 600 /root/private; is "it can't run what the person can't read" "$(run --id org.example.Home /root/private | cut -c1-49)" "innos-confine: /root/private: Permission denied ("
is "a bad name is refused" "$(run --id 'a" flags=(unconfined) {}' $app who)" "innos-confine: that isn't an app ID"

copy=/var/lib/innos/programs/$(sha256sum $app | cut -d' ' -f1)/program
is "even root can't edit the kept copy" "$(echo x 2>/dev/null >> $copy || echo refused)" refused
cp $copy /tmp/swap; echo '#' >> /tmp/swap; mv -f /tmp/swap $copy; chmod 555 $copy
is "a swapped copy won't start" "$(run --id org.example.Home $app home | head -1 | cut -c1-14)" "innos-confine:"
rm -r "$(dirname $copy)"
if [ -f /home/sam/test.AppImage ]; then
    is "a real AppImage runs" "$(run --id org.example.Image --ask /root/yes /home/sam/test.AppImage hello | tail -3)" $'from=AppImage hello\nlabel=innos.app.org.example.Image (enforce)\ndoc=secret-doc'
fi
is "nobody else can see its temporary files" "$(run --id org.example.Home $app temporary & sleep 1.5; runuser -u sam -- ls /var/tmp/innos-app-* 2>&1 | grep -c denied; wait)" $'1\ntemporary=wrote waited'
is "no rules, groups or temporary files are left" "$(nft list tables | grep -c innos_app; find /sys/fs/cgroup /var/tmp -name 'innos-app-*' | wc -l)" $'0\n0'
is "nothing is left running" "$(pgrep -x innos-confine | wc -l)" 0
echo "$fails failed"; exit $fails
