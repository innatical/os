#!/bin/bash
# Checks who innos says made an app, against a website and a GitHub that only exist in the VM. As root, after use.sh.
fails=0
is() { if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1"; echo "  wanted: $3"; echo "  got:    $2"; fails=$((fails + 1)); fi; }
openssl req -x509 -newkey rsa:2048 -nodes -days 9 -keyout /root/site.key -out /root/site.pem -subj /CN=test -addext subjectAltName=DNS:acme.test,DNS:api.github.com 2>/dev/null
cp /root/site.pem /usr/local/share/ca-certificates/site.crt; update-ca-certificates >/dev/null 2>&1
echo '127.0.0.1 acme.test api.github.com' >> /etc/hosts
rm -rf /var/lib/innos/permissions /var/lib/innos/programs /var/lib/innos/spaces /root/site; mkdir -p /root/site/{acme.test/.well-known,api.github.com/repos/acme,api.github.com/repositories/5}
systemd-run -q --collect --unit=site python3 /usr/local/bin/site.py; sleep 1
records=/var/lib/innos/permissions/1000
version() { cp /home/sam/test.AppImage /home/sam/$1; claim.py /home/sam/$1 "$2"; echo "$1" >> /home/sam/$1; sha256sum /home/sam/$1 | cut -d' ' -f1; }
label() { timeout 25 innos-confine --user sam /home/sam/$1 ${2:-hello} 2>&1 | grep -a "^label=\|couldn't be reached" | sed 's/.*innos.app.//; s/ (enforce)//; s/x-.*/contents/; s/.*reached.*/offline/'; }
said() { python3 -c "import json, sys; print(*[json.dumps(json.load(open(f))['publisher']) for f in sys.argv[1:]])" $records/${1:-*}.json; }
list() { echo "{\"apps\": [{\"id\": \"$1\", \"releases\": {\"$2\": [], \"$3\": []}}]}" > /root/site/acme.test/.well-known/innos-apps.json; }
site='zsync|https://acme.test/Acme.zsync' github='gh-releases-zsync|acme|editor|latest|Editor-*.zsync'

one=$(version Acme-1.AppImage "$site") two=$(version Acme-2.AppImage "$site") three=$(version Acme-3.AppImage "$site") four=$(version Acme-4.AppImage "$site")
is "a site without a list says nothing" "$(label Acme-1.AppImage) $(said)" "contents null"
first=$(ls $records); python3 - $records/$first <<'PY'
import json, sys
record = json.load(open(sys.argv[1])); record["answers"]["Music"] = True; json.dump(record, open(sys.argv[1], "w"))
PY
echo mine > /var/lib/innos/spaces/1000/${first%.json}/mine; rm /var/lib/innos/programs/$one/publisher.json
list test.acme.Editor $one $two
is "a listed app is the site's" "$(label Acme-1.AppImage) $(said)" 'web-test.acme.Editor {"name": "acme.test", "vouched": true}'
is "and keeps what it had before" "$(cat /var/lib/innos/spaces/1000/web-test.acme.Editor/mine; grep -c '"Music": true' $records/*; ls $records | wc -l)" $'mine\n1\n1'
rm /tmp/asked-for; label Acme-1.AppImage >/dev/null
is "it's only asked once" "$(cat /tmp/asked-for 2>/dev/null)" ""
is "the next version is the same app" "$(label Acme-2.AppImage)" web-test.acme.Editor
systemctl stop site
is "a new version waits if the site can't be reached" "$(label Acme-3.AppImage)" offline
is "but the ones already checked start" "$(label Acme-2.AppImage)" web-test.acme.Editor
systemd-run -q --collect --unit=site python3 /usr/local/bin/site.py; sleep 1
is "one the site doesn't list isn't theirs" "$(label Acme-3.AppImage) $(said 'x-*')" 'contents {"name": "acme.test", "vouched": false}'
list com.google.Editor $four $four
is "a site can't name someone else's app" "$(label Acme-4.AppImage)" contents
mkdir -p /var/lib/innos/publishers; echo '["an older key"]' > /var/lib/innos/publishers/web-test.acme.Editor.json
list test.acme.Editor $four $four; rm /var/lib/innos/programs/$four/publisher.json
is "a site that lost its key can't speak for the app" "$(label Acme-4.AppImage)" contents

real=$(version Editor-1.AppImage "$github") fake=$(version Editor-2.AppImage "$github")
echo '{"id": 5, "full_name": "acme/editor"}' > /root/site/api.github.com/repos/acme/editor
echo "[{\"assets\": [{\"size\": 1, \"digest\": \"sha256:$real\"}]}]" > /root/site/api.github.com/repositories/5/releases
is "a file GitHub has is the repository's" "$(label Editor-1.AppImage) $(said 'github-5')" 'github-5 {"name": "github.com/acme/editor", "vouched": true}'
is "one it doesn't have isn't" "$(label Editor-2.AppImage)" contents
systemctl stop site; sed -i '/acme.test/d' /etc/hosts
echo "$fails failed"; exit $fails
