set working-directory := ".."

shell_crates := "-p innos-shell -p innos-keyring -p innos-portal -p innos-installer"
shell_mounts := "-v \"" + justfile_directory() + "\":/os -v innos-shell-cargo:/cargo -v innos-shell-target:/os/target"
native_mounts := "-v \"" + justfile_directory() + "\":/os -v innatical-native-cargo:/cargo -v innatical-native-target:/os/crates/innos-ui/target"

[private]
gpui:
    ./scripts/gpui.sh

[private]
icons:
    ./scripts/icons.sh

# Run the desktop UI on this computer
preview: gpui icons
    cargo run --manifest-path crates/innos-ui/Cargo.toml -p innos-shell-ui

[private]
dev-image:
    docker build -q -t innos-shell-dev docker/shell >/dev/null

[private]
native-image: dev-image
    docker build -q -t innatical-native-dev docker/native >/dev/null

# Build the compositor (Docker)
build: dev-image
    docker run --rm {{shell_mounts}} --entrypoint cargo innos-shell-dev build --locked {{shell_crates}}

# Build the desktop UI for Linux (Docker)
ui: native-image gpui icons
    docker run --rm {{native_mounts}} -w /os/crates/innos-ui --entrypoint cargo innatical-native-dev build -p innos-shell-ui

# Build the desktop UI for the ISO
ui-release out arch="arm64": gpui icons
    #!/usr/bin/env bash
    set -euo pipefail
    platform="linux/{{arch}}"; base=innos-shell-dev; image=innatical-native-dev; target=innatical-native-target
    if [ "{{arch}}" = amd64 ]; then base=innos-shell-dev-amd64; image=innatical-native-dev-amd64; target=innatical-native-target-amd64; fi
    docker build -q --platform "$platform" -t "$base" docker/shell >/dev/null
    docker build -q --platform "$platform" --build-arg BASE="$base" -t "$image" docker/native >/dev/null
    mkdir -p "{{out}}"
    docker run --rm --platform "$platform" -v "$PWD":/os \
        -v innatical-native-cargo:/cargo -v "$target":/os/crates/innos-ui/target -v "{{out}}":/out -w /os/crates/innos-ui \
        --entrypoint sh "$image" -c 'cargo build --release --locked -p innos-shell-ui && cp target/release/innos-shell-ui /out/'
    echo "built {{out}}/innos-shell-ui"

# Build the web desktop
web profile="web": gpui icons
    ./scripts/web.sh {{profile}}

# Build the web desktop, unoptimised
web-dev: (web "web-dev")

# Build and sign the web desktop
web-signed out="target/desktop": gpui icons
    ./scripts/web.sh web "{{out}}"
    cd scripts/sign && bun install --frozen-lockfile --silent
    bun scripts/sign/web.js "{{out}}"

# Build the arm64 ISO (dev: with ssh)
iso mode="": dev-image iso-files arm-bins
    #!/usr/bin/env bash
    set -euo pipefail
    keys=""
    if [ "{{mode}}" = dev ]; then {{just_executable()}} shell dev-keys; keys="-v $PWD/image/out/authorized_keys:/keys/authorized_keys:ro"
    elif [ -n "{{mode}}" ]; then echo "use dev or nothing" >&2; exit 1; fi
    docker build -q -t innos-shell-image image >/dev/null
    docker run --rm --privileged -v "$PWD":/os:ro -v "$PWD/image/out":/out $keys \
        -v innos-shell-image-cache:/build/cache innos-shell-image

[private]
arm-bins: dev-image
    mkdir -p image/bin
    docker run --rm {{shell_mounts}} --entrypoint sh innos-shell-dev -c \
        'cargo build --release --locked {{shell_crates}} && cargo install --quiet --locked --root target/tools --git https://github.com/Supreeeme/xwayland-satellite --tag v0.8.3 xwayland-satellite && cp target/release/innos-shell target/release/innos-keyring target/release/innos-portal target/release/innos-installer target/tools/bin/xwayland-satellite image/bin/'
    cargo zigbuild --quiet --release --locked -p innos-core --no-default-features --features desktop --target aarch64-unknown-linux-musl
    cp target/aarch64-unknown-linux-musl/release/innos image/bin/innos
    {{just_executable()}} shell ui-release "$PWD/image/bin" arm64

[private]
dev-keys:
    mkdir -p image/out
    { cat ~/.ssh/*.pub 2>/dev/null; ssh-add -L 2>/dev/null; } | grep -E '^(ssh-|ecdsa-|sk-)' | sort -u > image/out/authorized_keys
    [ -s image/out/authorized_keys ] || { echo "no ssh public keys in ~/.ssh or ssh-agent" >&2; exit 1; }

# Build the PC ISO (dev: with ssh)
iso-pc mode="": iso-files pc-bins
    docker build -q --platform linux/amd64 -t innos-shell-image-amd64 image >/dev/null
    key="$HOME/.config/innatical/secure-boot.key"; keys=""; [ -f "$key" ] && keys="-v $key:/keys/secure-boot.key:ro"; \
    if [ "{{mode}}" = dev ]; then \
        {{just_executable()}} shell dev-keys; \
        keys="$keys -v $PWD/image/out/authorized_keys:/keys/authorized_keys:ro"; \
    elif [ -n "{{mode}}" ]; then echo "use dev or nothing" >&2; exit 1; fi; \
    docker run --rm --privileged --platform linux/amd64 -v "$PWD":/os:ro -v "$PWD/image/out":/out $keys \
        -v innos-shell-image-cache-amd64:/build/cache innos-shell-image-amd64

[private]
pc-bins:
    mkdir -p image/bin/amd64
    docker build -q --platform linux/amd64 -t innos-shell-dev-amd64 docker/shell >/dev/null
    docker run --rm --platform linux/amd64 -v "$PWD":/os -v innos-shell-cargo:/cargo -v innos-shell-target-amd64:/os/target \
        --entrypoint sh innos-shell-dev-amd64 -c \
        'cargo build --release --locked {{shell_crates}} && cargo install --quiet --locked --root target/tools --git https://github.com/Supreeeme/xwayland-satellite --tag v0.8.3 xwayland-satellite && cp target/release/innos-shell target/release/innos-keyring target/release/innos-portal target/release/innos-installer target/tools/bin/xwayland-satellite image/bin/amd64/'
    cargo zigbuild --quiet --release --locked -p innos-core --no-default-features --features desktop --target x86_64-unknown-linux-musl
    cp target/x86_64-unknown-linux-musl/release/innos image/bin/amd64/innos
    {{just_executable()}} shell ui-release "$PWD/image/bin/amd64" amd64

ssh := "ssh -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=5"

# Copy this checkout onto a live dev PC
push host="innos.local": iso-files pc-bins
    #!/usr/bin/env bash
    set -euo pipefail
    stage=$(mktemp -d)
    trap 'rm -rf "$stage"' EXIT
    cp -R image/layer/. "$stage/"
    for bin in innos-shell innos-shell-ui innos-keyring innos-portal innos-installer xwayland-satellite innos; do
        install -m 0755 "image/bin/amd64/$bin" "$stage/usr/local/bin/$bin"
    done
    install -m 0644 image/bin/innos.service "$stage/etc/systemd/system/innos.service"
    (cd "$stage" && find . -type f | COPYFILE_DISABLE=1 tar -czf - -T -) | {{ssh}} "root@{{host}}" \
        'tar -C / -xzf - --no-same-owner --no-overwrite-dir --warning=no-unknown-keyword \
        && chmod 0700 /var/lib/innos && systemctl daemon-reload && systemctl restart innos.service innos-shell.service'
    echo "pushed to {{host}}"

# Update an installed dev system
update target="vm":
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "{{target}}" = vm ]; then to=(-p 2222 root@127.0.0.1); else to=("root@{{target}}"); fi
    machine=$({{ssh}} "${to[@]}" uname -m) || { echo "couldn't reach {{target}} over ssh; is it installed from a dev ISO?" >&2; exit 1; }
    case "$machine" in
        aarch64) arch=arm64 platform=linux/arm64 image=innos-shell-image bins=image/bin; {{just_executable()}} shell arm-bins ;;
        x86_64) arch=amd64 platform=linux/amd64 image=innos-shell-image-amd64 bins=image/bin/amd64; {{just_executable()}} shell pc-bins ;;
        *) echo "{{target}} is $machine, which there's no image for" >&2; exit 1 ;;
    esac
    {{just_executable()}} shell dev-keys iso-files
    docker build -q --platform "$platform" -t "$image" image >/dev/null
    docker run --rm --privileged --platform "$platform" -v "$PWD":/os:ro -v "$PWD/image/out":/out \
        -v "$PWD/image/out/authorized_keys":/keys/authorized_keys:ro "$image" layer
    stage=$(mktemp -d)
    trap 'rm -rf "$stage"' EXIT
    cp "image/out/layer-$arch/zz-innos.squashfs" "$bins/innos-installer" "$stage/"
    (cd "$stage" && COPYFILE_DISABLE=1 tar -cf - zz-innos.squashfs innos-installer) | {{ssh}} "${to[@]}" \
        'set -e; rm -rf /var/tmp/innos-update; mkdir -p /var/tmp/innos-update; tar -C /var/tmp/innos-update -xf - --no-same-owner \
        && /var/tmp/innos-update/innos-installer apply-layer /var/tmp/innos-update/zz-innos.squashfs; rm -rf /var/tmp/innos-update'
    {{ssh}} "${to[@]}" 'systemctl reboot' || true
    echo "{{target}} is restarting into the update"

# Follow a PC's logs
pc-logs host="innos.local":
    {{ssh}} "root@{{host}}" journalctl -b -f

# Write an ISO to a USB stick
usb iso="" *force="":
    image/usb.sh "{{ if iso == "" { "image/out/innos-shell-amd64.iso" } else { iso } }}" {{force}}

# Make the Secure Boot signing key
secure-boot-key:
    test ! -e "$HOME/.config/innatical/secure-boot.key"
    umask 077 && openssl req -new -x509 -newkey rsa:2048 -nodes -sha256 -days 36500 \
        -subj "/CN=innatical Secure Boot module signing/" \
        -keyout "$HOME/.config/innatical/secure-boot.key" -outform DER -out image/base/secure-boot.der
    chmod 644 image/base/secure-boot.der

[private]
iso-files:
    mkdir -p image/bin image/out
    cp packaging/innos.service image/bin/innos.service

# Boot the ISO in QEMU (no: from disk)
vm usb="yes":
    #!/usr/bin/env bash
    set -euo pipefail
    [ -f image/out/disk.qcow2 ] || qemu-img create -q -f qcow2 image/out/disk.qcow2 40G
    [ -f image/out/vars.fd ] || cp "$(brew --prefix)/share/qemu/edk2-arm-vars.fd" image/out/vars.fd
    cd_args=()
    [ "{{usb}}" = no ] || cd_args=(-drive id=cd,if=none,media=cdrom,readonly=on,file=image/out/innos-shell-arm64.iso -device usb-storage,drive=cd,bootindex=0)
    command -v swtpm >/dev/null || { echo "the VM's TPM needs swtpm: brew install swtpm" >&2; exit 1; }
    mkdir -p image/out/tpm
    rm -f image/out/tpm.sock
    swtpm socket --tpm2 --tpmstate dir=image/out/tpm --ctrl type=unixio,path=image/out/tpm.sock --terminate --daemon
    until [ -S image/out/tpm.sock ]; do sleep 0.1; done
    qemu-system-aarch64 -M virt -accel hvf -cpu host -smp 4 -m 4096 \
        -chardev socket,id=tpm,path=image/out/tpm.sock -tpmdev emulator,id=tpm0,chardev=tpm -device tpm-tis-device,tpmdev=tpm0 \
        -drive if=pflash,format=raw,readonly=on,file="$(brew --prefix)/share/qemu/edk2-aarch64-code.fd" \
        -drive if=pflash,format=raw,file=image/out/vars.fd \
        -device virtio-gpu-pci -display vnc=127.0.0.1:1 \
        -device qemu-xhci -device usb-kbd -device usb-tablet \
        ${cd_args[@]+"${cd_args[@]}"} -drive id=disk,if=none,file=image/out/disk.qcow2 -device virtio-blk-pci,drive=disk,bootindex=1 \
        -nic user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:2222-:22 \
        -monitor unix:image/out/monitor.sock,server,nowait -serial unix:image/out/serial.sock,server,nowait

# Boot the ISO in QEMU, VNC on the LAN
vm-lan password="innos123" mouse="usb-tablet":
    #!/usr/bin/env bash
    set -euo pipefail
    if lsof -nP -iTCP:5901 -sTCP:LISTEN >/dev/null 2>&1; then
        echo "a VM is already running on port 5901; stop it first" >&2
        exit 1
    fi
    rm -f image/out/monitor.sock image/out/serial.sock
    qemu-system-aarch64 -M virt -accel hvf -cpu host -smp 4 -m 4096 \
        -drive if=pflash,format=raw,readonly=on,file="$(brew --prefix)/share/qemu/edk2-aarch64-code.fd" \
        -device virtio-gpu-pci -display vnc=0.0.0.0:1,password=on \
        -device qemu-xhci -device usb-kbd -device {{mouse}} \
        -drive id=cd,if=none,media=cdrom,readonly=on,file=image/out/innos-shell-arm64.iso -device usb-storage,drive=cd \
        -monitor unix:image/out/monitor.sock,server,nowait -serial unix:image/out/serial.sock,server,nowait &
    qemu=$!
    trap 'kill $qemu 2>/dev/null' INT TERM
    until [ -S image/out/monitor.sock ]; do sleep 0.2; done
    echo "set_password vnc {{password}}" | nc -U -w 1 image/out/monitor.sock >/dev/null
    echo "vnc://$(ipconfig getifaddr en0 || ipconfig getifaddr en1):5901, password {{password}}"
    wait $qemu
