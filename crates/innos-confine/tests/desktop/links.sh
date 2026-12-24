#!/bin/bash
# Opens links in an app from the store, through the desktop portal like a browser does. usage: links.sh [keep]
before='
mkdir -p /root/store /etc/systemd/system/innos.service.d; cd /root/store
cp /home/sam/Downloads/Acme.AppImage 1.0.AppImage; echo 1.0 > version
printf "[Service]\\nEnvironment=INNOS_API_URL=http://localhost:3900\\n" > /etc/systemd/system/innos.service.d/store.conf
printf "#!/bin/sh\\n[ \"\$1\" != --default-arch ] || echo aarch64\\n" > /usr/local/bin/flatpak; chmod 755 /usr/local/bin/flatpak
printf "[Desktop Entry]\\nType=Application\\nName=Installed\\nExec=/usr/bin/touch /tmp/unconfined-%%u\\nMimeType=x-scheme-handler/installed;\\n" > /usr/share/applications/Installed.desktop
systemd-run -q --unit store-site python3 /root/innos/catalog.py /root/store'
. "$(dirname "$0")/start.sh"
api() { in_vm "cd /root/innos; python3 api.py $*"; }
app=/api/linux/com.acme.notes
sam='runuser -u sam -- env XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus'
opens() { in_vm "$sam gdbus call --session -d org.freedesktop.portal.Desktop -o /org/freedesktop/portal/desktop -m org.freedesktop.portal.OpenURI.OpenURI '' '$1' '{}' >/dev/null; sleep ${2:-3}"; }
ask="gdbus call --session -d com.innatical.os -o /com/innatical/os/apps -m com.innatical.os.Apps.Open"
said() { in_vm 'journalctl -b --no-pager -o cat -t innos.app.store-com.acme.notes | grep -E "^(Link|Another copy): " | tail -1'; }
label() { in_vm 'cat /proc/$(pgrep -of "[/]AppRun")/attr/current | cut -d" " -f1' || true; }

api POST $app "'{\"name\":\"Acme Notes\",\"download\":true}'" >/dev/null; api settle >/dev/null; sleep 2
opens acme:one?x=1 7
is "a link starts the app that opens it, confined" "$(label) $(said)" "innos.app.store-com.acme.notes Link: acme:one?x=1"
opens acme:--two
is "the next one reaches the copy that's running" "$(running) $(said)" "1 Another copy: acme:--two"
is "which nobody else can hand anything" "$(in_vm 'stat -c %U:%a /run/innos-confined')" "root:700"
opens https://example.com/
is "it doesn't get web links by saying it opens them" "$(said)" "Another copy: acme:--two"
in_vm 'printf "[Default Applications]\nx-scheme-handler/https=com.acme.notes.desktop\n" > /home/sam/.config/mimeapps.list; chown sam: /home/sam/.config/mimeapps.list; sleep 1'
opens https://example.com/
is "but does once it's chosen for them" "$(said)" "Another copy: https://example.com/"
refused() { in_vm "$sam $1 $ask $2 2>&1 | grep -oE \"wasn't chosen|isn't a link|isn't a confined|AccessDenied\" | head -1; ls /tmp/unconfined* 2>/dev/null" || true; }
is "it can't be given links it doesn't open" "$(refused '' 'com.acme.notes other:x')" "wasn't chosen"
is "or options" "$(refused '' 'com.acme.notes -- --evil')" "isn't a link"
is "this can't start an app unconfined" "$(refused '' 'Installed installed:x')" "isn't a confined"
is "and confined apps can't use it" "$(refused 'aa-exec -p innos.app.store-com.acme.notes --' 'com.acme.notes acme:x')" "AccessDenied"
in_vm 'pkill -f "[/]AppRun"' || true; sleep 1.5
is "it leaves nothing" "$(running) $(in_vm 'pgrep -xc innos-confine; ls -A /var/tmp | grep -c innos-app' | tr '\n' ' ')" "0 0 0 "
api DELETE $app >/dev/null; api settle >/dev/null; sleep 2
is "removing it takes its links away" "$(in_vm 'ls /home/sam/.local/share/innos/portals/applications; cat /home/sam/.local/share/innos/portals/applications/mimeinfo.cache' | xargs)" "mimeinfo.cache [MIME Cache]"
finish "${1:-}"
