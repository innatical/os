#!/usr/bin/env bash
# Installs, updates, breaks and repairs innos on this machine. Only for a throwaway machine with systemd.
set -euo pipefail

[ "${INNOS_E2E_THROWAWAY:-}" = 1 ] || { echo "this installs innos on this machine; set INNOS_E2E_THROWAWAY=1 if that's fine" >&2; exit 1; }
cd "$(dirname "$0")/.."
image=${INNOS_E2E_IMAGE:-innos-drill}
work=$(mktemp -d)
token=innd_$(openssl rand -hex 20)
code=E2ESETUPCODE2345
url=https://127.0.0.1:8090/api

step() { printf '%s  %s\n' "$(date +%H:%M:%S)" "$*"; }
fail() {
    echo "FAIL $*" >&2
    sudo journalctl -u innos --no-pager -n 60 >&2 || true
    exit 1
}
until_ok() {
    local what=$1 end=$((SECONDS + $2))
    shift 2
    until "$@" >/dev/null 2>&1; do
        [ $SECONDS -lt $end ] || fail "waited too long for $what"
        sleep 1
    done
}
dev() { curl -fsSk -H "authorization: Bearer $token" -H 'content-type: application/json' "$@"; }
running() { sudo docker ps -q --filter label=com.docker.compose.project=innos-web | grep -q .; }
deployed() { dev "$url/dev/deploy" | python3 -c 'import json,sys; sys.exit(json.load(sys.stdin)["history"][0]["status"] != "done")'; }

mkdir -p "$work/new/server-ui" "$work/broken"
if [ -n "${INNOS_E2E_BIN:-}" ]; then
    cp "$INNOS_E2E_BIN/innos" "$INNOS_E2E_BIN/inn" "$work/new/"
else
    box=$(docker create "$image")
    docker cp "$box:/usr/local/bin/innos" "$work/new/innos"
    docker cp "$box:/usr/local/bin/inn" "$work/new/inn"
    docker rm "$box" >/dev/null
fi
printf '#!/bin/sh\nexit 1\n' >"$work/broken/innos"
cp "$work/new/inn" "$work/broken/inn"
chmod +x "$work"/*/inn*

sudo mkdir -p /etc/innos
printf '{ "cluster_advertise": "127.0.0.1:8091", "cluster": { "name": "e2e", "secret": "%s" }, "developer_token": "%s", "setup_code": "%s" }\n' \
    "$(openssl rand -hex 24)" "$token" "$code" | sudo tee /etc/innos/config.json >/dev/null
sudo chmod 600 /etc/innos/config.json

step "installing"
sudo sh install.sh "$work/new/innos"
until_ok "the first start" 60 dev "$url/dev/check"
curl -fsSk -o /dev/null -H 'content-type: application/json' "$url/setup" -d "{\"code\":\"$code\",\"username\":\"ada\",\"password\":\"innos-e2e-password\"}" || fail "setting up"
sudo inn os fingerprint | grep -qE '[0-9A-Fa-f]{2}' || fail "inn can't print the fingerprint"

step "deploying"
dev -X PUT "$url/dev/deploy" -o /dev/null -d '{"source":"[services.web]\nimage = \"busybox:1.37\"\nbackground = true\ninit = true\ncommand = [\"sleep\", \"infinity\"]\nvolumes = { data = \"/data\" }\n[services.echo]\nimage = \"busybox:1.37\"\ninit = true\ncommand = [\"nc\", \"-lk\", \"-p\", \"9000\", \"-e\", \"cat\"]\nport = 9000\n"}'
until_ok "the deploy" 180 deployed
running || fail "the service isn't running"
box=$(sudo docker ps -q --filter label=com.docker.compose.project=innos-web)
sudo docker exec "$box" sh -c 'echo kept > /data/x'
heard() { sudo docker exec "$box" cat /tmp/heard; }
hears_more_than() { [ "$(heard | wc -l)" -gt "$1" ]; }
answers() { sudo docker exec "$box" sh -c 'echo hello | timeout 5 nc echo.innos 9000' | grep -q hello; }
until_ok "one service to find another" 60 answers
sudo docker exec -d "$box" sh -c '(n=0; while :; do n=$((n+1)); echo $n; sleep 0.1; done) | nc echo.innos 9000 >/tmp/heard; echo closed >>/tmp/heard'
until_ok "one service to reach another" 60 hears_more_than 5

step "installing over it, like an update"
sudo sh install.sh "$work/new/innos"
until_ok "the second start" 60 dev "$url/dev/check"
[ "$(sudo docker ps -q --filter label=com.docker.compose.project=innos-web)" = "$box" ] || fail "updating innos restarted the service"
until_ok "a connection between services to go on" 30 hears_more_than $(($(heard | wc -l) + 5))
said=$(heard)
[ "$said" = "$(seq "$(wc -l <<<"$said")")" ] || fail "updating innos cut or changed a connection between services: $(tail -n 3 <<<"$said")"

step "installing a version that doesn't start"
if sudo sh install.sh "$work/broken/innos" >"$work/broken.log" 2>&1; then fail "a broken version was called fine"; fi
grep -q "previous one is running again" "$work/broken.log" || fail "it didn't go back: $(cat "$work/broken.log")"
until_ok "the previous version" 60 dev "$url/dev/check"
cmp -s /usr/local/bin/innos "$work/new/innos" || fail "the previous version isn't back"

step "crashing innos"
sudo systemctl kill -s KILL innos
sleep 1
until_ok "systemd to start it again" 60 dev "$url/dev/check"
[ "$(sudo docker ps -q --filter label=com.docker.compose.project=innos-web)" = "$box" ] || fail "a crash restarted the service"

step "overloading the machine"
pid=$(systemctl show -P MainPID innos)
grep -q '/innos.slice/' "/proc/$pid/cgroup" || fail "innos shares its share of the machine with everything else"
[ "$(cat "/proc/$pid/oom_score_adj")" = -900 ] || fail "Linux could stop innos when memory runs out"
[ "$(cat /sys/fs/cgroup/innos.slice/memory.min)" -gt 0 ] || fail "no memory is kept for innos"
for slice in system user; do
    [ "$(cat "/sys/fs/cgroup/$slice.slice/memory.max")" != max ] || fail "$slice programs can use all the memory"
done
[ "$(sudo awk '/VmLck/ { print $2 }' "/proc/$pid/status")" -gt 10000 ] || fail "innos can be dropped from memory"
sudo docker run -d --name hog --network none busybox:1.37 sh -c 'for i in $(seq 64); do while :; do :; done & done; while :; do tail /dev/zero; done' >/dev/null
sleep 3
for _ in $(seq 40); do
    dev -m 1 -o /dev/null "$url/dev/check" || fail "innos took over a second to answer on a busy machine"
    sleep 0.25
done
sudo docker rm -f hog >/dev/null
[ "$(systemctl show -P MainPID innos)" = "$pid" ] || fail "innos restarted on a busy machine"

step "restarting Docker"
sudo systemctl restart docker
until_ok "the service to come back" 120 running
until_ok "innos to answer" 60 dev "$url/dev/check"
[ "$(sudo docker exec "$(sudo docker ps -q --filter label=com.docker.compose.project=innos-web)" cat /data/x)" = kept ] || fail "the data is gone"

step "checking what other people on the machine can read"
for file in /etc/innos/config.json /var/lib/innos; do
    if sudo -u nobody test -r "$file"; then fail "$file can be read by anyone"; fi
done
step "passed"
