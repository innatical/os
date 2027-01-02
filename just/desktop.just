set working-directory := ".."

desktop_crates := "-p innos-keyring -p innos-portal -p innos-companion -p innos-diskd -p innos-unlock -p innos-confine"
compositor := "--manifest-path crates/innos-compositor/Cargo.toml --target-dir target"
desktop_mounts := "-v \"" + justfile_directory() + "\":/os -v innos-desktop-cargo:/cargo -v innos-desktop-target:/os/target"
native_mounts := "-v \"" + justfile_directory() + "\":/os -v innos-native-cargo:/cargo -v innos-native-target:/os/crates/innos-ui/target"

[private]
smithay:
    ./scripts/smithay.sh

[private]
base2histogram:
    ./scripts/base2histogram.sh

# Run the desktop on this computer against a test server (or: mock, gallery)
preview server="http://localhost:8090" *args="":
    #!/usr/bin/env bash
    set -euo pipefail
    case "{{server}}" in
        mock|gallery) ;;
        *) curl -sf -m 3 -o /dev/null "{{server}}/api/status" || { echo "no innos server at {{server}}; start one with: just server up" >&2; exit 1; } ;;
    esac
    cargo run --manifest-path crates/innos-ui/Cargo.toml -p innos-desktop-ui -- "{{server}}" {{args}}

# Open the whole desktop on made-up data with a control panel for apps, sizes and pictures, no server needed
demo *args:
    cargo build --quiet --manifest-path crates/innos-ui/Cargo.toml -p innos-demo
    crates/innos-ui/target/debug/innos-demo live {{args}}

# Save a picture of that desktop without opening a window: just desktop shot files@left secrets@right out.png
shot *args:
    cargo build --quiet --manifest-path crates/innos-ui/Cargo.toml -p innos-demo
    crates/innos-ui/target/debug/innos-demo {{ if args == "" { "help" } else { "shot" } }} {{args}}

# Serve the server's web UI on made-up data, for a browser or a phone simulator. Build it first with: just server ui
web *args:
    cargo build --quiet --manifest-path crates/innos-ui/Cargo.toml -p innos-demo
    crates/innos-ui/target/debug/innos-demo web {{args}}

# Open one app in its own window: files, store, system, secrets, settings, deploy, terminal or displays. On a Mac it shows the Mac's own files unless you give a server
app name *args: base2histogram
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --manifest-path crates/innos-ui/Cargo.toml -p innos-desktop-ui
    ui=crates/innos-ui/target/debug/innos-desktop-ui
    if [ "$(uname)" != Darwin ] || [ -n "{{args}}" ]; then exec "$ui" app {{name}} {{args}}; fi
    case "{{name}}" in deploy|terminal|displays) exec "$ui" app {{name}} ;; esac
    RUST_LOG="${RUST_LOG:-warn}" cargo run -p innos-desktop --example mac -- "$ui" app {{name}}

# Open the store with the live app catalog, no server needed: dark or light
store mode="dark":
    #!/usr/bin/env bash
    set -euo pipefail
    case "{{mode}}" in dark|light) ;; *) echo "dark or light?" >&2; exit 1 ;; esac
    cargo build --manifest-path crates/innos-ui/Cargo.toml -p innos-desktop-ui
    exec python3 -I scripts/store-preview.py crates/innos-ui/target/debug/innos-desktop-ui {{mode}}

[private]
dev-image:
    docker build -q -t innos-desktop-dev docker/desktop >/dev/null

[private]
native-image: dev-image
    docker build -q -t innos-native-dev docker/native >/dev/null

# Build the compositor (Docker)
build: dev-image smithay base2histogram
    docker run --rm {{desktop_mounts}} --entrypoint sh innos-desktop-dev -c 'cargo build --locked {{desktop_crates}} && cargo build --locked {{compositor}}'

# Build the desktop UI for Linux (Docker)
ui: native-image
    docker run --rm {{native_mounts}} -e FONTAWESOME_PACKAGE_TOKEN -w /os/crates/innos-ui --entrypoint cargo innos-native-dev build -p innos-desktop-ui

# Build the desktop UI for the ISO
ui-release out arch="arm64":
    #!/usr/bin/env bash
    set -euo pipefail
    platform="linux/{{arch}}"; base=innos-desktop-dev; image=innos-native-dev; target=innos-native-target
    if [ "{{arch}}" = amd64 ]; then base=innos-desktop-dev-amd64; image=innos-native-dev-amd64; target=innos-native-target-amd64; fi
    docker build -q --platform "$platform" -t "$base" docker/desktop >/dev/null
    docker build -q --platform "$platform" --build-arg BASE="$base" -t "$image" docker/native >/dev/null
    mkdir -p "{{out}}"
    docker run --rm --platform "$platform" -e FONTAWESOME_PACKAGE_TOKEN -v "$PWD":/os \
        -v innos-native-cargo:/cargo -v "$target":/os/crates/innos-ui/target -v "{{out}}":/out -w /os/crates/innos-ui \
        --entrypoint sh "$image" -c 'cargo build --release --locked -p innos-desktop-ui && cp target/release/innos-desktop-ui /out/'
    echo "built {{out}}/innos-desktop-ui"

# Move the images to last week's Debian and the newest NVIDIA driver and Mac kernel (or to the newest Debian, or a snapshot like 20261225T143819Z)
packages snapshot="":
    sh scripts/image-packages.sh {{snapshot}}

# Build the arm64 ISO (dev: with ssh)
iso mode="": dev-image iso-files arm-bins
    #!/usr/bin/env bash
    set -euo pipefail
    keys=$({{just_executable()}} desktop image-keys "{{mode}}")
    docker build -q -t innos-desktop-image image >/dev/null
    docker run --rm --privileged -v "$PWD":/os:ro -v "$PWD/image/out":/out $keys \
        -v innos-desktop-image-cache:/build/cache innos-desktop-image

[private]
arm-bins: dev-image smithay base2histogram
    mkdir -p image/bin
    docker run --rm {{desktop_mounts}} --entrypoint sh innos-desktop-dev -c \
        'cargo build --release --locked {{desktop_crates}} && cargo build --release --locked {{compositor}} && cargo install --quiet --locked --root target/tools --git https://github.com/Supreeeme/xwayland-satellite --tag v0.8.3 xwayland-satellite && cp target/release/innos-desktop target/release/innos-keyring target/release/innos-portal target/release/innos-companion target/release/innos-diskd target/release/innos-unlock target/release/innos-confine target/tools/bin/xwayland-satellite image/bin/'
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo zigbuild --quiet --release --locked -p innos-desktop --bin innos --target aarch64-unknown-linux-musl
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo zigbuild --quiet --release --locked -p innos-cli --target aarch64-unknown-linux-musl
    cp target/aarch64-unknown-linux-musl/release/innos target/aarch64-unknown-linux-musl/release/inn image/bin/
    {{just_executable()}} desktop ui-release "$PWD/image/bin" arm64

# Build the ISO for Apple silicon Macs, on Asahi's kernel (dev: with ssh)
iso-mac mode="": dev-image iso-files arm-bins
    #!/usr/bin/env bash
    set -euo pipefail
    keys=$({{just_executable()}} desktop image-keys "{{mode}}")
    docker build -q -t innos-desktop-image image >/dev/null
    docker run --rm --privileged -e INNOS_VARIANT=mac -v "$PWD":/os:ro -v "$PWD/image/out":/out $keys \
        -v innos-desktop-image-cache-mac:/build/cache innos-desktop-image

# Prints the image build's key mounts. Local builds sign the TPM boot policy with a dev key that only unseals disks installed from your own builds.
[private]
image-keys mode="":
    #!/usr/bin/env bash
    set -euo pipefail
    dir="$HOME/.config/innos"
    if [ ! -f "$dir/pcr-signing-dev.key" ]; then
        mkdir -p "$dir"
        (umask 077 && openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$dir/pcr-signing-dev.key" 2>/dev/null)
    fi
    keys="-v $dir/pcr-signing-dev.key:/keys/pcr-signing-dev.key:ro"
    [ -f "$dir/secure-boot.key" ] && keys="$keys -v $dir/secure-boot.key:/keys/secure-boot.key:ro"
    if [ "{{mode}}" = dev ]; then
        {{just_executable()}} desktop dev-keys
        keys="$keys -v $PWD/image/out/authorized_keys:/keys/authorized_keys:ro"
    elif [ -n "{{mode}}" ]; then
        echo "use dev or nothing" >&2
        exit 1
    fi
    echo "$keys"

[private]
dev-keys:
    mkdir -p image/out
    { cat ~/.ssh/*.pub 2>/dev/null; ssh-add -L 2>/dev/null; } | grep -E '^(ssh-|ecdsa-|sk-)' | sort -u > image/out/authorized_keys
    [ -s image/out/authorized_keys ] || { echo "no ssh public keys in ~/.ssh or ssh-agent" >&2; exit 1; }

# Build the PC ISO (dev: with ssh)
iso-pc mode="": iso-files pc-bins
    docker build -q --platform linux/amd64 -t innos-desktop-image-amd64 image >/dev/null
    keys=$({{just_executable()}} desktop image-keys "{{mode}}"); \
    docker run --rm --privileged --platform linux/amd64 -v "$PWD":/os:ro -v "$PWD/image/out":/out $keys \
        -v innos-desktop-image-cache-amd64:/build/cache innos-desktop-image-amd64

[private]
pc-bins: smithay base2histogram
    mkdir -p image/bin/amd64
    docker build -q --platform linux/amd64 -t innos-desktop-dev-amd64 docker/desktop >/dev/null
    docker run --rm --platform linux/amd64 -v "$PWD":/os -v innos-desktop-cargo:/cargo -v innos-desktop-target-amd64:/os/target \
        --entrypoint sh innos-desktop-dev-amd64 -c \
        'cargo build --release --locked {{desktop_crates}} && cargo build --release --locked {{compositor}} && cargo install --quiet --locked --root target/tools --git https://github.com/Supreeeme/xwayland-satellite --tag v0.8.3 xwayland-satellite && cp target/release/innos-desktop target/release/innos-keyring target/release/innos-portal target/release/innos-companion target/release/innos-diskd target/release/innos-unlock target/release/innos-confine target/tools/bin/xwayland-satellite image/bin/amd64/'
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo zigbuild --quiet --release --locked -p innos-desktop --bin innos --target x86_64-unknown-linux-musl
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo zigbuild --quiet --release --locked -p innos-cli --target x86_64-unknown-linux-musl
    cp target/x86_64-unknown-linux-musl/release/innos target/x86_64-unknown-linux-musl/release/inn image/bin/amd64/
    {{just_executable()}} desktop ui-release "$PWD/image/bin/amd64" amd64

# Install test-signed ISOs in QEMU and check disk encryption: x86, arm64, arm64-debian or all
vmtest *args:
    image/vmtest/vmtest.sh {{args}}

ssh := "ssh -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=5"

# Copy this checkout onto a live dev PC
push host="innos.local": iso-files pc-bins
    #!/usr/bin/env bash
    set -euo pipefail
    stage=$(mktemp -d)
    trap 'rm -rf "$stage"' EXIT
    cp -R image/layer/. "$stage/"
    for bin in innos-desktop innos-desktop-ui innos-keyring innos-portal innos-companion innos-diskd innos-unlock innos-confine xwayland-satellite innos inn; do
        install -m 0755 "image/bin/amd64/$bin" "$stage/usr/local/bin/$bin"
    done
    install -m 0644 image/bin/innos.service "$stage/etc/systemd/system/innos.service"
    (cd "$stage" && find . -type f | COPYFILE_DISABLE=1 tar -czf - -T -) | {{ssh}} "root@{{host}}" \
        'tar -C / -xzf - --no-same-owner --no-overwrite-dir --warning=no-unknown-keyword \
        && chmod 0700 /var/lib/innos && systemctl daemon-reload && systemctl restart innos.service innos-desktop.service'
    echo "pushed to {{host}}"

# Update an installed dev system
update target="vm":
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "{{target}}" = vm ]; then to=(-p 2222 root@127.0.0.1); else to=("root@{{target}}"); fi
    machine=$({{ssh}} "${to[@]}" uname -m) || { echo "couldn't reach {{target}} over ssh; is it installed from a dev ISO?" >&2; exit 1; }
    case "$machine" in
        aarch64) arch=arm64 platform=linux/arm64 image=innos-desktop-image bins=image/bin; {{just_executable()}} desktop arm-bins ;;
        x86_64) arch=amd64 platform=linux/amd64 image=innos-desktop-image-amd64 bins=image/bin/amd64; {{just_executable()}} desktop pc-bins ;;
        *) echo "{{target}} is $machine, which there's no image for" >&2; exit 1 ;;
    esac
    {{just_executable()}} desktop iso-files
    keys=$({{just_executable()}} desktop image-keys dev)
    docker build -q --platform "$platform" -t "$image" image >/dev/null
    docker run --rm --privileged --platform "$platform" -v "$PWD":/os:ro -v "$PWD/image/out":/out $keys "$image" layer
    stage=$(mktemp -d)
    trap 'rm -rf "$stage"' EXIT
    cp "image/out/layer-$arch/zz-innos.squashfs" "$bins/innos-diskd" "$stage/"
    (cd "$stage" && COPYFILE_DISABLE=1 tar -cf - zz-innos.squashfs innos-diskd) | {{ssh}} "${to[@]}" \
        'set -e; rm -rf /var/tmp/innos-update; mkdir -p /var/tmp/innos-update; tar -C /var/tmp/innos-update -xf - --no-same-owner \
        && /var/tmp/innos-update/innos-diskd apply-layer /var/tmp/innos-update/zz-innos.squashfs; rm -rf /var/tmp/innos-update'
    {{ssh}} "${to[@]}" 'systemctl reboot' || true
    echo "{{target}} is restarting into the update"

# Follow a PC's logs
pc-logs host="innos.local":
    {{ssh}} "root@{{host}}" journalctl -b -f

# Write an ISO to a USB stick
usb iso="" *force="":
    image/usb.sh "{{ if iso == "" { "image/out/innos-desktop-amd64.iso" } else { iso } }}" {{force}}

# Make the Secure Boot signing key
secure-boot-key:
    test ! -e "$HOME/.config/innos/secure-boot.key"
    umask 077 && openssl req -new -x509 -newkey rsa:2048 -nodes -sha256 -days 36500 \
        -subj "/CN=innaticalOS Secure Boot module signing/" \
        -keyout "$HOME/.config/innos/secure-boot.key" -outform DER -out image/base/secure-boot.der
    chmod 644 image/base/secure-boot.der

[private]
iso-files:
    mkdir -p image/bin image/out
    packaging/desktop-service.sh > image/bin/innos.service

# Boot the ISO in QEMU (no: from disk)
vm usb="yes":
    #!/usr/bin/env bash
    set -euo pipefail
    [ -f image/out/disk.qcow2 ] || qemu-img create -q -f qcow2 image/out/disk.qcow2 40G
    [ -f image/out/vars.fd ] || cp "$(brew --prefix)/share/qemu/edk2-arm-vars.fd" image/out/vars.fd
    iso=$(ls -t image/out/innos-desktop-arm64.iso image/out/innos-desktop-arm64-dev.iso 2>/dev/null | head -1)
    cd_args=()
    [ "{{usb}}" = no ] || cd_args=(-drive id=cd,if=none,media=cdrom,readonly=on,file="$iso" -device usb-storage,drive=cd,bootindex=0)
    [ "{{usb}}" = no ] || echo "booting $iso"
    command -v swtpm >/dev/null || { echo "the VM's TPM needs swtpm: brew install swtpm" >&2; exit 1; }
    mkdir -p image/out/tpm
    rm -f image/out/tpm.sock
    swtpm socket --tpm2 --tpmstate dir=image/out/tpm --ctrl type=unixio,path=image/out/tpm.sock --terminate --daemon
    echo "screen: vnc://127.0.0.1:5901, password innos"
    until [ -S image/out/tpm.sock ]; do sleep 0.1; done
    qemu-system-aarch64 -M virt -accel hvf -cpu host -smp 4 -m 4096 \
        -chardev socket,id=tpm,path=image/out/tpm.sock -tpmdev emulator,id=tpm0,chardev=tpm -device tpm-tis-device,tpmdev=tpm0,ppi=off \
        -drive if=pflash,format=raw,readonly=on,file="$(brew --prefix)/share/qemu/edk2-aarch64-code.fd" \
        -drive if=pflash,format=raw,file=image/out/vars.fd \
        -device virtio-gpu-pci -object secret,id=vnc,data=innos -display vnc=127.0.0.1:1,password-secret=vnc \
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
        -drive id=cd,if=none,media=cdrom,readonly=on,file=image/out/innos-desktop-arm64.iso -device usb-storage,drive=cd \
        -monitor unix:image/out/monitor.sock,server,nowait -serial unix:image/out/serial.sock,server,nowait &
    qemu=$!
    trap 'kill $qemu 2>/dev/null' INT TERM
    until [ -S image/out/monitor.sock ]; do sleep 0.2; done
    echo "set_password vnc {{password}}" | nc -U -w 1 image/out/monitor.sock >/dev/null
    echo "vnc://$(ipconfig getifaddr en0 || ipconfig getifaddr en1):5901, password {{password}}"
    wait $qemu
