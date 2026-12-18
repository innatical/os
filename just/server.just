set working-directory := ".."
set dotenv-load
set dotenv-path := "../.env"

dev_api := "https://api.innatical.test"
dev_relay := "host.docker.internal:8443"

# Start a test server (real or dev API)
up api="real":
    #!/usr/bin/env bash
    set -euo pipefail
    case "{{api}}" in
        real) other=dev; url= relay= build=--build subnet=10.212.0.0/24 ;;
        dev) other=real; url={{dev_api}} relay={{dev_relay}} build= subnet=10.210.0.0/24 ;;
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
    INNOS_SUBNET="$subnet" INNOS_API_URL="$url" INNOS_DEV_CA="$ca" INNOS_RELAY_CONNECT="$relay" docker compose -p "innos-{{api}}" up $build --detach
    until docker compose -p "innos-{{api}}" exec -T innos docker info >/dev/null 2>&1; do sleep 1; done
    sleep 1
    echo "http://localhost:8090 on the {{api}} API"
    docker compose -p "innos-{{api}}" exec -T innos innos setup-code 2>/dev/null || true

[private]
gpui:
    ./scripts/gpui.sh

[private]
icons:
    ./scripts/icons.sh

# Build the server's web UI
ui profile="web": gpui icons
    ./scripts/web.sh {{profile}}

# Build the server's web UI, unoptimised
ui-dev: (ui "web-dev")

# Build and sign the server's web UI
ui-signed out="target/server-ui": gpui icons
    ./scripts/web.sh web "{{out}}"
    cd scripts/sign && bun install --frozen-lockfile --silent
    bun scripts/sign/web.js "{{out}}"

# Build the built-in apps
builtin:
    apps/build.sh

# Print the setup code
code api="real":
    docker compose -p innos-{{api}} exec innos innos setup-code

# Follow logs
logs api="real":
    docker compose -p innos-{{api}} logs --follow

# Stop the test servers
down:
    docker compose -p innos-real down
    docker compose -p innos-dev down

# Run a test cluster
cluster *args:
    docker/cluster.sh {{args}}

# Erase a test server
reset api:
    docker compose -p innos-{{api}} down --volumes

# Install this checkout on a server over ssh, with its UI unsigned
deploy server: gpui icons
    #!/usr/bin/env bash
    set -euo pipefail
    arch=$(ssh "{{server}}" uname -m)
    dirty=$(git diff --quiet HEAD -- || echo .dirty)
    export INNOS_VERSION="$(cargo pkgid --offline -p innos-core | sed 's/.*[#@]//')-dev.$(git rev-parse --short HEAD)$dirty"
    ./scripts/web.sh web target/server-ui-dev
    export INNOS_SERVER_UI_DEV=target/server-ui-dev
    packaging/release.sh "linux-$arch"
    cargo run --locked --quiet -p innos-cli -- os update --archive "target/dist/innos-server-linux-$arch.tar.gz" "{{server}}"
    ssh -t "{{server}}" 'sudo sh -c "mkdir -p /var/lib/innos/update && echo dev > /var/lib/innos/update/channel && rm -f /var/lib/innos/update/beta"'
