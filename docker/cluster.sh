#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
project=${INNOS_CLUSTER_PROJECT:-innos-cluster}
base=${INNOS_CLUSTER_PORT:-8090}
image=${INNOS_IMAGE:-innos-dev}
file=dev/cluster.yaml
prefix=server
if [ "$project" != innos-cluster ]; then
    file=dev/$project.yaml
    prefix=$project
fi
user=ada
password=innatical-test
name="Test lab"

port() { echo $((base + 100 * $1)); }
url() { echo "https://localhost:$(port "$1")"; }
compose() { docker compose -p "$project" -f "$file" --project-directory . "$@"; }
count() { compose config --services 2>/dev/null | grep -c '^server-' || true; }

usage() {
    cat >&2 <<EOF
usage: docker/cluster.sh up [count] [dev]   start fresh servers (default 3), on the dev API with dev
       docker/cluster.sh link         set up server-1 and add the others to its cluster
       docker/cluster.sh code <n>     print server n's setup code
       docker/cluster.sh stop <n>     stop server n, to watch the others carry on
       docker/cluster.sh start <n>    start it again
       docker/cluster.sh logs [n]     follow the logs
       docker/cluster.sh shell <n>    open a shell on server n
       docker/cluster.sh down         stop them all, keeping their data
       docker/cluster.sh reset        stop them all and erase everything
EOF
    exit 1
}

shared_networks() {
    [ "$project" = innos-cluster ] || return 0
    for network in innos-dev_default innos-real_default; do
        docker network inspect "$network" >/dev/null 2>&1 && echo "$network"
    done
    return 0
}

write() {
    local total=$1 api=${2:-real} ca= url= relay= networks
    if [ "$api" = dev ]; then
        url=https://api.innatical.test
        relay=host.docker.internal:8443
    fi
    networks=$(shared_networks)
    mkdir -p dev
    if [ -f ~/.portless/ca.pem ]; then
        cp ~/.portless/ca.pem dev/portless-ca.pem
        ca=/etc/innos/dev/portless-ca.pem
    fi
    {
        echo "services:"
        for n in $(seq 1 "$total"); do
            cat <<EOF
  server-$n:
    image: $image
    pull_policy: never
    hostname: $prefix-$n
    privileged: true
    init: true
    environment:
      DOCKER_TLS_CERTDIR: ""
      TINI_SUBREAPER: ""
      INNOS_CLUSTER_ADVERTISE: $prefix-$n:8091
      INNOS_DESKTOP_URL: \${INNOS_DESKTOP_URL:-}
      INNOS_DEV_CA: $ca
      INNOS_API_URL: $url
      INNOS_RELAY_CONNECT: $relay
    extra_hosts:
      - "innatical.test:host-gateway"
      - "api.innatical.test:host-gateway"
    ports:
      - "127.0.0.1:$(port "$n"):8090"
    volumes:
      - ./dev:/etc/innos/dev:ro
      - innos-$n:/var/lib/innos
      - docker-$n:/var/lib/docker
      - home-$n:/home
      - accounts-$n:/var/lib/innos-accounts
    networks:
      - default
EOF
            for network in $networks; do
                echo "      - $network"
            done
        done
        echo "networks:"
        echo "  default:"
        if [ "$project" = innos-cluster ]; then
            printf '    ipam:\n      config:\n        - subnet: 10.211.0.0/24\n'
        fi
        for network in $networks; do
            printf '  %s:\n    external: true\n' "$network"
        done
        echo "volumes:"
        for n in $(seq 1 "$total"); do
            printf '  innos-%s:\n  docker-%s:\n  home-%s:\n  accounts-%s:\n' "$n" "$n" "$n" "$n"
        done
    } >"$file"
}

ready() {
    until compose exec -T "server-$1" sh -c 'docker info >/dev/null 2>&1 && test -s /var/lib/innos/innos.pid' 2>/dev/null; do
        if [ -z "$(compose ps --status running -q "server-$1")" ]; then
            echo "server-$1 stopped:" >&2
            compose logs --tail 20 "server-$1" >&2
            exit 1
        fi
        sleep 1
    done
}

code() { compose exec -T "server-$1" innos setup-code 2>/dev/null; }

call() {
    local n=$1 method=$2 path=$3 body=${4:-} token=${5:-}
    local args=(-sk -X "$method" -H "content-type: application/json" --fail-with-body)
    [ -n "$token" ] && args+=(-H "authorization: Bearer $token")
    [ -n "$body" ] && args+=(--data "$body")
    if ! curl "${args[@]}" "$(url "$n")/api$path"; then
        echo "server-$n refused $method $path" >&2
        return 1
    fi
}

field() { sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p"; }

sign_in() {
    local n=$1 setup
    setup=$(code "$n" || true)
    if [ -n "$setup" ]; then
        curl -s --fail-with-body -X POST -H "authorization: Setup $setup" \
            "http://localhost:$(port "$n")/api/setup/local" >/dev/null
        until curl -sk -o /dev/null "$(url "$n")/api/status"; do sleep 0.5; done
        setup=$(code "$n")
        call "$n" POST /setup "{\"code\":\"$setup\",\"username\":\"$user\",\"password\":\"$password\"}" | field token
    else
        call "$n" POST /login "{\"username\":\"$user\",\"password\":\"$password\"}" | field token
    fi
}

link() {
    local total token admin setup
    total=$(count)
    [ "$total" -gt 0 ] || { echo "no servers; run docker/cluster.sh up first" >&2; exit 1; }
    for n in $(seq 1 "$total"); do
        ready "$n"
    done
    admin=$(sign_in 1)
    call 1 PUT /edition '{"edition":"pro"}' "$admin" >/dev/null
    if ! call 1 GET /cluster "" "$admin" | grep -q '"servers"'; then
        call 1 POST /cluster "{\"name\":\"$name\"}" "$admin" >/dev/null
    fi
    for n in $(seq 2 "$total"); do
        setup=$(code "$n" || true)
        if [ -z "$setup" ]; then
            echo "server-$n is already set up"
            continue
        fi
        call 1 POST /cluster/servers "{\"address\":\"$prefix-$n\",\"code\":\"$setup\"}" "$admin" >/dev/null
        echo "server-$n added from server-1"
    done
    echo
    echo "Linked. Sign in to server-1 at $(url 1) as $user / $password."
}

up() {
    local total=${1:-3} api=${2:-real}
    [[ "$api" =~ ^(real|dev)$ ]] || { echo "use real or dev" >&2; exit 1; }
    [[ "$total" =~ ^[1-9]$ ]] || { echo "use a count from 1 to 9" >&2; exit 1; }
    [ -f "$file" ] && compose down --remove-orphans >/dev/null 2>&1 || true
    write "$total" "$api"
    if [ -n "${INNOS_SKIP_BUILD:-}" ]; then
        :
    elif [ "$api" = dev ]; then
        docker/build-local.sh
    else
        docker build -q -f docker/Dockerfile -t "$image" . >/dev/null
    fi
    compose up --detach --remove-orphans
    for n in $(seq 1 "$total"); do
        ready "$n"
    done
    echo
    for n in $(seq 1 "$total"); do
        echo "server-$n  http://localhost:$(port "$n")  setup code $(code "$n" || echo "already set up")"
    done
    echo
    if [ -n "$(shared_networks)" ]; then
        echo "They share a network with your just server up server, so add them from it by name, like server-1."
    else
        echo "Add servers 2 and up from server-1 by name, like server-2."
    fi
    echo "Or run docker/cluster.sh link to do it all."
}

[ $# -gt 0 ] || usage
command=$1
shift
case "$command" in
    up) up "$@" ;;
    link) link ;;
    code) [ $# -eq 1 ] || usage; code "$1" ;;
    stop) [ $# -eq 1 ] || usage; compose stop "server-$1" ;;
    start) [ $# -eq 1 ] || usage; compose start "server-$1" ;;
    logs) compose logs --follow ${1:+"server-$1"} ;;
    shell) [ $# -eq 1 ] || usage; compose exec "server-$1" bash ;;
    down) compose down ;;
    reset) compose down --volumes --remove-orphans; rm -f "$file" ;;
    *) usage ;;
esac
