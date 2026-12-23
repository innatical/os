#!/bin/sh
# Turns the VM into an innos desktop from what's in /root/innos, then signs sam in. As root.
set -e
cd /root/innos
mv bin/* /usr/local/bin/; chmod 755 /usr/local/bin/*
cp -r layer/. /; systemctl daemon-reload; udevadm settle
systemctl start innos.service; systemctl start --no-block innos-desktop.service
for _ in $(seq 40); do [ -S /run/innos/seat/greeter.sock ] && break; sleep 0.25; done
python3 signin.py
