#!/bin/bash
# Starts apps from .desktop files in the home folder, as a file's default app and through the portal. usage: launchers.sh [keep]
before='
launchers=/home/sam/.local/share/applications; mkdir -p $launchers /home/sam/.config
launcher() { printf "[Desktop Entry]\\nType=Application\\nName=%s\\nExec=%s\\nMimeType=%s;\\n" "$2" "$3" "$4" > "$1/$2.desktop"; }
launcher $launchers Acme "\"/home/sam/Downloads/Acme.AppImage\" %f" text/plain
launcher $launchers Loose "/home/sam/loose %u" x-scheme-handler/loose
launcher /usr/share/applications Installed "/usr/local/bin/installed %u" x-scheme-handler/installed
for f in /home/sam/loose /usr/local/bin/installed; do printf "#!/bin/sh\\necho \"\$0 \$1\" >> /tmp/started\\n" > $f; chmod 755 $f; done
echo "owed 40" > /home/sam/Documents/taxes.txt; echo private > /home/sam/Documents/diary.txt
mkdir -p /home/sam/.config/innos; echo "{\"pins\":[{\"kind\":\"file\",\"path\":\"/home/sam/Documents/taxes.txt\",\"mime\":\"text/plain\"}]}" > /home/sam/.config/innos/dock.json
printf "[Default Applications]\\nx-scheme-handler/loose=Loose.desktop\\nx-scheme-handler/installed=Installed.desktop\\n" > /home/sam/.config/mimeapps.list
printf "[MIME Cache]\\nx-scheme-handler/loose=Loose.desktop;\\n" > $launchers/mimeinfo.cache
printf "[MIME Cache]\\nx-scheme-handler/installed=Installed.desktop;\\n" > /usr/share/applications/mimeinfo.cache
chown -R sam:sam /home/sam'
. "$(dirname "$0")/start.sh"
app() { in_vm 'p=$(pgrep -of "[/]AppRun"); '"$1"; }
opens() { in_vm 'rm -f /tmp/started; runuser -u sam -- env XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus gdbus call --session -d org.freedesktop.portal.Desktop \
    -o /org/freedesktop/portal/desktop -m org.freedesktop.portal.OpenURI.OpenURI "" '"$1"' "{}" >/dev/null; sleep 2; cat /tmp/started 2>/dev/null' || true; }

screen wait=2 click=791,753 wait=7 "shot=$work/9-launcher.png"
is "a file opens in an app with a launcher in the home folder" "$(in_vm 'journalctl -b --no-pager -o cat | grep -a "^Opened"')" "Opened taxes.txt: owed 40"
is "which runs confined" "$(app 'cut -c1-12 /proc/$p/attr/current')" innos.app.x-
is "and can change that file" "$(in_vm 'tail -1 /home/sam/Documents/taxes.txt')" "seen by Acme"
is "but doesn't get the ones next to it" "$(app 'nsenter -t $p -m -S 1000 -G 1000 find /run/user/1000/doc -type f -printf "%f\n"') $(windows)" "taxes.txt 0"
is "a link opens in an installed app" "$(opens installed:hi)" "/usr/local/bin/installed installed:hi"
is "and never in an unconfined one from the home folder" "$(opens loose:hi)" ""
finish "${1:-}"
