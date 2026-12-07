#!/bin/sh
set -eu
for ca in /etc/innos-shell/ca/*.pem; do
    [ -f "$ca" ] && cp "$ca" "/usr/local/share/ca-certificates/$(basename "$ca" .pem).crt"
done
update-ca-certificates >/dev/null 2>&1 || true
Xvfb :1 -screen 0 "${SIZE:-1280x800}x24" -nolisten tcp >/tmp/xvfb.log 2>&1 &
until [ -e /tmp/.X11-unix/X1 ]; do sleep 0.1; done
x11vnc -display :1 -forever -shared -quiet -passwd innos -rfbport 5900 >/tmp/x11vnc.log 2>&1 &
(until xdotool search --name innos-shell windowfocus >/dev/null 2>&1; do sleep 0.2; done) &
exec "$@"
