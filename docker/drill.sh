#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
project=innos-drill
file=docker/drill.yaml
image=${INNOS_DRILL_IMAGE:-innos-drill}
base=${INNOS_DRILL_BASE:-}
sync=${INNOS_DRILL_SYNC:-true}
logs=${INNOS_DRILL_LOGS:-$PWD/target/drill-logs}
port=${INNOS_DRILL_PORT_0:-9390}
client_image="ghcr.io/innatical/postgres:18.7-trixie-vector0.8.7-pool1.26.2@sha256:37589e4e0f39edbd8e51d746f70a0b63d20ca499eae9f202c81a70a11a0e8e6b"
export INNOS_DRILL_IMAGE=$image

usage() {
    cat >&2 <<EOF
usage: docker/drill.sh [drill ...]   build the image, bring up the bed, deploy, run the drills, tear down
       docker/drill.sh build         only build the $image image
       docker/drill.sh down          tear down a bed left up with INNOS_DRILL_KEEP=1

drills: partition stream kill freeze blip lossy oneway diskfull (all by default)

INNOS_DRILL_SYNC=true|false   synchronous replication for the database (default true)
INNOS_DRILL_BASE=<image>      layer the drill tools over this innos image instead of compiling
INNOS_DRILL_LOAD=<file.tar>   docker load the drill image from a file instead of building
INNOS_DRILL_SKIP_BUILD=1      use the $image image as it is
INNOS_DRILL_LOGS=<dir>        where logs go (default target/drill-logs)
INNOS_DRILL_KEEP=1            leave the bed up afterwards
EOF
    exit 1
}

compose() { docker compose -p "$project" -f "$file" --project-directory . "$@"; }
say() { printf '%s  %s\n' "$(date +%H:%M:%S)" "$*"; }

build() {
    if [ -n "${INNOS_DRILL_LOAD:-}" ]; then
        docker load -q -i "$INNOS_DRILL_LOAD"
        return
    fi
    [ -z "${INNOS_DRILL_SKIP_BUILD:-}" ] || return 0
    if [ -z "$base" ]; then
        local target empty
        case "$(docker info --format '{{.Architecture}}')" in
            aarch64 | arm64) target=aarch64-unknown-linux-musl ;;
            x86_64 | amd64) target=x86_64-unknown-linux-musl ;;
            *) echo "unsupported Docker architecture" >&2; exit 1 ;;
        esac
        rustup target list --installed | grep -qx "$target" || rustup target add "$target"
        apps/build.sh
        ./scripts/base2histogram.sh
        export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
        cargo zigbuild --profile local --locked -p innos-server -p innos-cli --target "$target"
        empty=$(mktemp -d)
        echo "document.body.textContent = 'drill build without the web desktop'" >"$empty/boot.js"
        docker build -q --target local --build-context bin="${CARGO_TARGET_DIR:-target}/$target/local" \
            --build-context ui="$empty" -f docker/Dockerfile -t innos-drill-base . >/dev/null
        rm -rf "$empty"
        base=innos-drill-base
    fi
    docker build -q --build-arg BASE="$base" -f docker/drill.Dockerfile -t "$image" docker >/dev/null
}

configure() {
    local secret token
    secret=$(openssl rand -hex 24)
    token=innd_$(openssl rand -hex 20)
    export INNOS_DRILL_DIR
    INNOS_DRILL_DIR=$(mktemp -d /tmp/innos-drill.XXXXXX)
    chmod 755 "$INNOS_DRILL_DIR"
    printf '{ "witness": true, "cluster_advertise": "innos-drill-witness:8091", "cluster": { "name": "drill", "secret": "%s" }, "developer_token": "%s" }\n' \
        "$secret" "$token" >"$INNOS_DRILL_DIR/witness.json"
    for n in 1 2; do
        printf '{ "cluster_advertise": "innos-drill-%s:8091", "cluster": { "secret": "%s", "join": "innos-drill-witness:8091" } }\n' \
            "$n" "$secret" >"$INNOS_DRILL_DIR/server-$n.json"
    done
    echo "$token" >"$INNOS_DRILL_DIR/token"
}

ready() {
    until compose exec -T "$1" sh -c 'docker info >/dev/null 2>&1 && test -s /var/lib/innos/innos.pid' 2>/dev/null; do
        if [ -z "$(compose ps --status running -q "$1")" ]; then
            echo "$1 stopped:" >&2
            compose logs --tail 20 "$1" >&2
            exit 1
        fi
        sleep 1
    done
}

cluster_file() {
    local script
    script=$(base64 <docker/drill-client.sh | tr -d '\n')
    cat <<EOF
[databases.main]
engine = "postgres"
version = "18"
copies = 2
synchronous = $sync

[services.client]
background = true
image = "$client_image"
copies = 2
on = ["innos-drill-1", "innos-drill-2"]
databases = { main = "drill" }
command = ["bash", "-c", "echo $script | base64 -d > /tmp/client.sh && exec bash /tmp/client.sh stream"]
EOF
}

deploy() {
    local body start out
    body=$(cluster_file | python3 -I -c 'import json, sys; print(json.dumps({"source": sys.stdin.read()}))')
    start=$SECONDS
    until out=$(curl -sk --fail-with-body -X PUT -H "content-type: application/json" \
        -H "authorization: Bearer $(cat "$INNOS_DRILL_DIR/token")" --data "$body" \
        "https://127.0.0.1:$port/api/dev/deploy" 2>&1); do
        if [ $((SECONDS - start)) -gt 300 ]; then
            echo "the cluster never took the deploy: $out" >&2
            exit 1
        fi
        sleep 3
    done
    say "deployed: ${out:0:200}"
}

collect() {
    mkdir -p "$logs"
    compose logs --no-color --timestamps >"$logs/servers.log" 2>&1 || true
    for n in 1 2; do
        local s=$project-server-$n-1
        docker exec "$s" docker ps -a >"$logs/containers-$n.txt" 2>&1 || continue
        for c in $(docker exec "$s" docker ps -a --format '{{.Names}}' 2>/dev/null | grep -E '^innos-(client|main)-'); do
            docker exec "$s" docker logs --timestamps "$c" >"$logs/server-$n-$c.log" 2>&1 || true
        done
    done
}

down() {
    INNOS_DRILL_DIR=${INNOS_DRILL_DIR:-/nonexistent} compose down --volumes --remove-orphans --timeout 5 >/dev/null 2>&1 || true
}

cleanup() {
    local status=$?
    if [ -n "${INNOS_DRILL_DIR:-}" ]; then
        collect
        if [ -z "${INNOS_DRILL_KEEP:-}" ]; then
            down
            rm -rf "$INNOS_DRILL_DIR"
        else
            say "left the bed up; config in $INNOS_DRILL_DIR, tear down with docker/drill.sh down"
        fi
    fi
    exit $status
}

case "${1:-}" in
    -h | --help | help) usage ;;
    build) build; exit ;;
    down) down; rm -rf /tmp/innos-drill.??????; exit ;;
esac

build
down
configure
trap cleanup EXIT
mkdir -p "$logs"
compose --progress quiet up --detach
for s in witness server-1 server-2; do
    ready "$s"
done
deploy
INNOS_CLUSTER_PROJECT=$project docker/db-failover.sh settle
INNOS_CLUSTER_PROJECT=$project DRILL_SYNC=$sync DRILL_LOGS=$logs docker/db-failover.sh "$@" 2>&1 | tee "$logs/drills.log"
exit "${PIPESTATUS[0]}"
