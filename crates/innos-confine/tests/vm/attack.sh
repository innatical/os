#!/bin/sh
# Runs the attacks without and with confinement. As root in a VM with a user called sam.
mkdir -p /run/innos/seat; [ -e /run/innos/innos.sock ] || echo > /run/innos/innos.sock
printf '[D-BUS Service]\nName=org.example.Mail\nExec=/bin/false\n' > /usr/share/dbus-1/services/org.example.Mail.service
as="--uid=1000 -p KeyringMode=shared -E HOME=/home/sam -E XDG_RUNTIME_DIR=/run/user/1000 -E DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus"
systemctl stop victim 2>/dev/null
rm -f /home/sam/.bashrc.bak /tmp/victim-of-attacks /dev/shm/victim-of-attacks
systemd-run -q --collect --unit=victim $as python3 /usr/local/bin/victim.py victim-of-attacks
sleep 1; systemctl is-active -q victim || { echo "the victim isn't running"; exit 1; }
[ "$1" = confined ] || { echo "== unconfined"; systemd-run -q --collect --pipe --wait $as python3 /usr/local/bin/attacks.py; }
echo "== confined"; timeout 60 innos-confine --user sam --id org.example.Attacker /usr/local/bin/attacks.py
