#!/bin/sh
set -eu

RELEASES=
CHECKSUMS=
CDN=https://cdn.innatical.com/releases/os
DOCKER_REPO=https://download.docker.com/linux
DOCKER_PACKAGES="docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin"
DOCKER_SOCKET=/var/run/docker.sock

say() {
    printf '%s\n' "$*"
}

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

has() {
    command -v "$1" >/dev/null 2>&1
}

fetch() {
    has curl || die "curl is required"
    curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 -o "$2" "$1" || die "couldn't download $1"
}

check_system() {
    [ "$(id -u)" = 0 ] || die "run this as root, for example with sudo"
    [ "$(uname -s)" = Linux ] || die "innaticalOS needs Linux"
    [ -d /run/systemd/system ] || die "innaticalOS needs systemd"
    [ "$(getconf LONG_BIT)" = 64 ] || die "innaticalOS needs a 64-bit system"
    case "$(uname -m)" in
        x86_64 | aarch64) arch=$(uname -m) ;;
        *) die "innaticalOS doesn't support $(uname -m)" ;;
    esac
    [ -r /etc/os-release ] || die "can't tell which distribution this is"
    . /etc/os-release
}

latest() {
    fetch "$CDN/$1/channels/stable.json" "$tmp/stable.json"
    version=$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$tmp/stable.json" | head -n 1)
    [ -n "$version" ] || die "couldn't tell which version of innaticalOS is current"
    fetch "$CDN/$1/$version/install.sh" "$tmp/install.sh"
    grep -qx "RELEASES=$CDN/$1/$version" "$tmp/install.sh" || die "the installer for $version isn't pinned to it"
    # shellcheck disable=SC2086
    sh "$tmp/install.sh" ${client:+--client} ${connect:+--connect}
    exit
}

get_innos() {
    case "$1" in
        "")
            [ -n "$RELEASES" ] || latest "$flavor"
            archive=innos-$flavor-linux-$arch.tar.gz
            say "Downloading innaticalOS"
            download "$archive"
            ;;
        *.tar.gz)
            [ -f "$1" ] || die "$1 doesn't exist"
            cp "$1" "$tmp/innos.tar.gz"
            archive=innos.tar.gz
            ;;
        *)
            [ -f "$1" ] || die "$1 doesn't exist"
            unit=$(dirname "$0")/packaging/innos.service
            [ -f "$unit" ] || die "run install.sh from a checkout to install a local binary"
            [ -f "$(dirname "$1")/inn" ] || die "put inn next to $1 to install a local binary"
            cp "$1" "$tmp/innos"
            cp "$(dirname "$1")/inn" "$tmp/inn"
            cp "$unit" "$tmp/innos.service"
            [ ! -d "$(dirname "$1")/server-ui" ] || cp -R "$(dirname "$1")/server-ui" "$tmp/server-ui"
            return
            ;;
    esac
    tar -xzf "$tmp/$archive" -C "$tmp" innos inn innos.service || die "$archive isn't an innaticalOS archive"
    if tar -tzf "$tmp/$archive" | grep -q '^server-ui/'; then
        tar -xzf "$tmp/$archive" -C "$tmp" server-ui || die "$archive isn't an innaticalOS archive"
    fi
    if tar -tzf "$tmp/$archive" | grep -q '^server-ui-dev/'; then
        tar -xzf "$tmp/$archive" -C "$tmp" server-ui-dev || die "$archive isn't an innaticalOS archive"
    fi
}

SERVER_UI=/usr/local/share/innos/server-ui
DEV_UI=/usr/local/share/innos/server-ui-dev
DEV_UNIT=/etc/systemd/system/innos.service.d/dev-ui.conf

put_server_ui() {
    rm -rf "$SERVER_UI.new"
    mkdir -p "$(dirname "$SERVER_UI")"
    cp -R "$1" "$SERVER_UI.new"
    rm -rf "$SERVER_UI"
    mv "$SERVER_UI.new" "$SERVER_UI"
}

sha256() {
    if has sha256sum; then
        sha256sum "$1"
    else
        shasum -a 256 "$1"
    fi | cut -d ' ' -f 1
}

download() {
    fetch "$RELEASES/$1" "$tmp/$1"
    if [ -n "$CHECKSUMS" ]; then
        expected=$(printf '%s\n' $CHECKSUMS | awk -F : -v name="$1" '$1 == name { print $2 }')
        [ -n "$expected" ] || die "this installer has no checksum for $1"
    else
        fetch "$RELEASES/$1.sha256" "$tmp/$1.sha256"
        expected=$(cut -d ' ' -f 1 "$tmp/$1.sha256")
    fi
    [ "$(sha256 "$tmp/$1")" = "$expected" ] || die "the download doesn't match its checksum"
}

install_client() {
    case "$(uname -s)-$(uname -m)" in
        Darwin-arm64) archive=innos-macos-aarch64.tar.gz ;;
        Darwin-x86_64) archive=innos-macos-x86_64.tar.gz ;;
        Linux-x86_64 | Linux-aarch64) archive=innos-server-linux-$(uname -m).tar.gz ;;
        *) die "innaticalOS doesn't run on $(uname -s) $(uname -m)" ;;
    esac
    [ -n "$RELEASES" ] || latest server
    say "Downloading innaticalOS"
    download "$archive"
    tar -xzf "$tmp/$archive" -C "$tmp" inn || die "$archive isn't an innaticalOS archive"
    if [ "$(id -u)" = 0 ] || [ -w /usr/local/bin ]; then
        dir=/usr/local/bin
    else
        dir=$HOME/.local/bin
    fi
    mkdir -p "$dir"
    rm -f "$dir/inn"
    install -m 0755 "$tmp/inn" "$dir/inn"
    say ""
    say "Installed inn to $dir."
    case ":$PATH:" in
        *":$dir:"*) ;;
        *) say "Add $dir to your PATH to use it." ;;
    esac
    say "Run 'inn os install <server>' to install innaticalOS on a server over ssh."
}

unsupported() {
    die "can't install Docker on ${PRETTY_NAME:-this system}. Install Docker with the Compose plugin, then run this again."
}

apt_install() {
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-remove "$@"
}

add_apt_repo() {
    grep -rqs download.docker.com /etc/apt/sources.list /etc/apt/sources.list.d && return
    if [ -n "${UBUNTU_CODENAME:-}" ]; then
        base=ubuntu
        codename=$UBUNTU_CODENAME
    else
        base=debian
        codename=${DEBIAN_CODENAME:-${VERSION_CODENAME:-}}
    fi
    curl -fsIL -o /dev/null "$DOCKER_REPO/$base/dists/$codename/Release" || unsupported
    install -m 0755 -d /etc/apt/keyrings || return
    fetch "$DOCKER_REPO/$base/gpg" "$tmp/docker.asc"
    install -m 0644 "$tmp/docker.asc" /etc/apt/keyrings/docker.asc || return
    cat >/etc/apt/sources.list.d/docker.sources <<EOF
Types: deb
URIs: $DOCKER_REPO/$base
Suites: $codename
Components: stable
Architectures: $(dpkg --print-architecture)
Signed-By: /etc/apt/keyrings/docker.asc
EOF
}

add_dnf_repo() {
    grep -rqs download.docker.com /etc/yum.repos.d && return
    case "$ID" in
        fedora | centos | rhel | rocky) base=$ID ;;
        almalinux) base=alma ;;
        ol) base=oracle ;;
        *) unsupported ;;
    esac
    fetch "$DOCKER_REPO/$base/docker-ce.repo" "$tmp/docker-ce.repo"
    install -m 0644 "$tmp/docker-ce.repo" /etc/yum.repos.d/docker-ce.repo
}

package_manager() {
    [ -e /run/ostree-booted ] && unsupported
    for manager in apt-get dnf pacman zypper; do
        has "$manager" && return
    done
    unsupported
}

install_docker() {
    package_manager
    say "Installing Docker"
    case "$manager" in
        apt-get)
            apt-get update &&
                apt_install ca-certificates curl &&
                add_apt_repo &&
                apt-get update &&
                apt_install $DOCKER_PACKAGES
            ;;
        dnf)
            add_dnf_repo &&
                dnf install -y $DOCKER_PACKAGES
            ;;
        pacman) pacman -S --needed --noconfirm docker docker-compose ;;
        zypper) zypper --non-interactive install docker docker-compose ;;
    esac || die "Docker didn't install. If it conflicts with another package, remove that package and run this again."
}

install_compose() {
    package_manager
    say "Installing Docker Compose"
    case "$manager" in
        apt-get)
            apt-get update || die "couldn't update the package list"
            if dpkg -s docker-ce >/dev/null 2>&1; then
                apt_install docker-compose-plugin
            elif apt-cache show docker-compose-v2 >/dev/null 2>&1; then
                apt_install docker-compose-v2
            else
                apt_install docker-compose
            fi
            ;;
        dnf)
            if rpm -q docker-ce >/dev/null 2>&1; then
                dnf install -y docker-compose-plugin
            else
                dnf install -y docker-compose
            fi
            ;;
        pacman) pacman -S --needed --noconfirm docker-compose ;;
        zypper) zypper --non-interactive install docker-compose ;;
    esac || die "Docker Compose didn't install. Install the Compose plugin, then run this again."
}

# The service can't see plugins in a home directory.
compose_works() {
    HOME=/nonexistent docker compose version >/dev/null 2>&1
}

docker_works() {
    docker --host "unix://$DOCKER_SOCKET" info >/dev/null 2>&1
}

ensure_docker() {
    if has docker; then
        case "$(docker --version 2>/dev/null)" in
            *podman*) die "the docker command here is Podman. Remove podman-docker and run this again." ;;
        esac
    else
        [ ! -e /snap/bin/docker ] || die "the Docker snap isn't supported. Remove it and run this again."
        install_docker
    fi
    compose_works || install_compose
    compose_works || die "Docker Compose still isn't available. Install the Compose plugin, then run this again."
    docker_works || systemctl enable --now docker.service || die "Docker didn't start. Check: journalctl -u docker"
    docker_works || die "Docker isn't reachable at $DOCKER_SOCKET. Check: journalctl -u docker"
}

start_innos() {
    systemctl daemon-reload
    systemctl enable innos.service
    systemctl restart innos.service
    sleep 3
    systemctl is-active --quiet innos.service
}

install_innos() {
    say "Installing innaticalOS"
    previous=
    if [ -f /usr/local/bin/innos ] && [ -f /etc/systemd/system/innos.service ]; then
        mkdir "$tmp/previous"
        cp -p /usr/local/bin/innos /etc/systemd/system/innos.service "$tmp/previous/"
        [ ! -d "$SERVER_UI" ] || cp -Rp "$SERVER_UI" "$tmp/previous/server-ui"
        previous=$tmp/previous
    fi
    [ ! -d "$tmp/server-ui" ] || put_server_ui "$tmp/server-ui"
    rm -rf "$DEV_UI" "$DEV_UNIT"
    if [ -d "$tmp/server-ui-dev" ]; then
        cp -R "$tmp/server-ui-dev" "$DEV_UI"
        mkdir -p "$(dirname "$DEV_UNIT")"
        printf '[Service]\nEnvironment=INNOS_DESKTOP_LOCAL=%s\n' "$DEV_UI" >"$DEV_UNIT"
    fi
    install -m 0755 "$tmp/innos" /usr/local/bin/innos
    install -m 0644 "$tmp/innos.service" /etc/systemd/system/innos.service
    rm -f /usr/local/bin/inn
    install -m 0755 "$tmp/inn" /usr/local/bin/inn
    start_innos && return
    [ -n "$previous" ] || die "innaticalOS didn't start. Check: journalctl -u innos"
    say "The new version didn't start. Going back to the previous one."
    install -m 0755 "$previous/innos" /usr/local/bin/innos
    install -m 0644 "$previous/innos.service" /etc/systemd/system/innos.service
    [ ! -d "$previous/server-ui" ] || put_server_ui "$previous/server-ui"
    start_innos || die "the previous version didn't start either. Check: journalctl -u innos"
    die "the new version didn't start, so the previous one is running again. Check: journalctl -u innos"
}

finish() {
    [ -z "$connect" ] || return 0
    say ""
    say "innaticalOS is running."
    say "If this is a new server, run 'sudo inn os setup-code', then open http://<this server>:8090 from the same network."
    say "Or skip the network: run 'inn os connect <this server>' on your computer to set it up over ssh."
    if has firewall-cmd && firewall-cmd --state >/dev/null 2>&1; then
        say "firewalld is on. If the page doesn't load, run: sudo firewall-cmd --permanent --add-port=8090/tcp && sudo firewall-cmd --reload"
    elif has ufw && ufw status 2>/dev/null | grep -q '^Status: active'; then
        say "ufw is on. If the page doesn't load, run: sudo ufw allow 8090/tcp"
    fi
}

main() {
    client=
    connect=
    while [ $# -gt 0 ]; do
        case "$1" in
            --client) client=1 ;;
            --connect) connect=1 ;;
            *) break ;;
        esac
        shift
    done
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    if [ -n "$client" ] || [ "$(uname -s)" = Darwin ]; then
        install_client
        return
    fi
    PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
    export PATH
    check_system
    flavor=server
    ! grep -Eqs '"desktop_user"[[:space:]]*:[[:space:]]*"' /etc/innos/config.json || flavor=desktop
    get_innos "${1:-}"
    [ "$flavor" = desktop ] || ensure_docker
    install_innos
    finish
}

main "$@"
