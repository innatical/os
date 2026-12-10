set dotenv-load

dev_api := "https://api.innatical.test"
dev_relay := "host.docker.internal:8443"

# Run the test container on the real API, or a local one with `just up dev`.
up api="real":
    #!/usr/bin/env bash
    set -euo pipefail
    case "{{api}}" in
        real) other=dev; url= relay= build=--build ;;
        dev) other=real; url={{dev_api}} relay={{dev_relay}} build= ;;
        *) echo "use real or dev" >&2; exit 1 ;;
    esac
    docker compose -p "innos-$other" down
    ca=
    if [ -f ~/.portless/ca.pem ]; then
        mkdir -p dev
        cp ~/.portless/ca.pem dev/portless-ca.pem
        ca=/etc/innos/dev/portless-ca.pem
    fi
    [ -n "$build" ] || docker/build-local.sh
    INNOS_API_URL="$url" INNOS_DEV_CA="$ca" INNOS_RELAY_CONNECT="$relay" docker compose -p "innos-{{api}}" up $build --detach
    until docker compose -p "innos-{{api}}" exec -T innos docker info >/dev/null 2>&1; do sleep 1; done
    sleep 1
    echo "http://localhost:8090 on the {{api}} API"
    docker compose -p "innos-{{api}}" exec -T innos innos setup-code 2>/dev/null || true

# Print the version for the next release, like 26.50.0. `just next-version beta` gives the next pre-release.
next-version kind="":
    packaging/next-version.sh {{kind}}

# Build the apps that ship inside innos, like Notes, into builtin/.
builtin:
    apps/build.sh

# Print the setup code.
code api="real":
    docker compose -p innos-{{api}} exec innos innos setup-code

logs api="real":
    docker compose -p innos-{{api}} logs --follow

down:
    docker compose -p innos-real down
    docker compose -p innos-dev down

# Run several test servers to try clusters: `just cluster up 3`, then `just cluster link`.
cluster *args:
    docker/cluster.sh {{args}}

# Erase one test server, including its account and apps.
reset api:
    docker compose -p innos-{{api}} down --volumes

# Build this checkout and install it on a server over ssh.
deploy server:
    #!/usr/bin/env bash
    set -euo pipefail
    arch=$(ssh "{{server}}" uname -m)
    dirty=$(git diff --quiet HEAD -- || echo .dirty)
    export INNOS_VERSION="$(cargo pkgid --offline | sed 's/.*[#@]//')-dev.$(git rev-parse --short HEAD)$dirty"
    packaging/release.sh "linux-$arch"
    cargo run --locked --quiet -- update --archive "target/dist/innos-linux-$arch.tar.gz" "{{server}}"
