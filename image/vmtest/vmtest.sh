#!/usr/bin/env bash
# Builds a test-signed desktop ISO, installs it in QEMU with Secure Boot and a software TPM, and checks the encrypted boot chain.
# "password" installs without a TPM or Secure Boot, where sign-in passwords unlock the disk.
# usage: image/vmtest/vmtest.sh [x86] [arm64] [arm64-debian] [password] [all] [--reuse-iso] [--keep]
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
S=${VMTEST_DIR:-$repo/image/out/vmtest}
ACCEL=${ACCEL:-tcg,thread=multi}
SHIM_LOCK=605dab50-e046-4300-abb6-3dd810dd8b23
reuse=0
keep=0
platforms=()

usage() {
    sed -n 2,4p "$0" | sed 's/^# //' >&2
    exit 2
}

for arg in "$@"; do
    case $arg in
        --reuse-iso) reuse=1 ;;
        --keep) keep=1 ;;
        all) platforms+=(x86 arm64 arm64-debian password) ;;
        x86 | arm64 | arm64-debian | password) platforms+=("$arg") ;;
        *) usage ;;
    esac
done
[ ${#platforms[@]} -gt 0 ] || platforms=(x86 arm64 arm64-debian password)

log() { printf '\033[1m==> %s\033[0m\n' "$*" >&2; }
ok() { printf '    \033[32mok\033[0m %s\n' "$*" >&2; }
die() {
    printf '\033[31mFAIL\033[0m %s\n' "$*" >&2
    exit 1
}

for tool in docker qemu-img swtpm openssl python3 ssh nc rsync perl; do
    command -v "$tool" >/dev/null || die "$tool is missing (on a Mac: brew install qemu swtpm)"
done
docker info >/dev/null 2>&1 || die "docker isn't running"
qshare=${QEMU_SHARE:-$(cd "$(dirname "$(command -v qemu-img)")/../share/qemu" && pwd)}
mkdir -p "$S/logs" "$S/fw"

fwvars() {
    [ -x "$S/venv/bin/virt-fw-vars" ] || { python3 -m venv "$S/venv" && "$S/venv/bin/pip" install -q cryptography pefile && "$S/venv/bin/pip" install -q --no-deps virt-firmware; }
    "$S/venv/bin/virt-fw-vars" "$@" >"$S/logs/virt-fw-vars.log" 2>&1 || { cat "$S/logs/virt-fw-vars.log" >&2; die "virt-fw-vars failed"; }
}

keys() {
    local k=$S/keys
    [ -f "$k/pcr-signing.key" ] && mv "$k/pcr-signing.key" "$k/pcr-signing-dev.key" && rm -f "$k/test-only"
    if [ ! -f "$k/ssh" ]; then
        mkdir -p "$k"
        ssh-keygen -q -t ed25519 -N '' -C "innos VM test" -f "$k/ssh"
        cp "$k/ssh.pub" "$k/authorized_keys"
        reuse=0
    fi
    [ -f "$k/pcr-signing-dev.key" ] && return
    log "Making throwaway signing keys"
    mkdir -p "$k"
    (
        cd "$k"
        umask 077
        openssl req -new -x509 -newkey rsa:2048 -nodes -sha256 -days 3650 -subj "/CN=innaticalOS VM test Secure Boot/" \
            -keyout secure-boot.key -outform DER -out secure-boot.der 2>/dev/null
        openssl req -new -x509 -newkey rsa:2048 -nodes -sha256 -days 3650 -subj "/CN=innos VM test module signing/" \
            -keyout modsign.key -out modsign.pem 2>/dev/null
        openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out pcr-signing-dev.key 2>/dev/null
        chmod 644 secure-boot.der modsign.pem
    )
}

firmware() {
    case $1 in
        x86)
            CODE=$qshare/edk2-x86_64-secure-code.fd
            TEMPLATE=$S/fw/x86-vars.fd
            [ -f "$CODE" ] || die "$CODE is missing; set QEMU_SHARE to QEMU's firmware directory"
            [ -f "$TEMPLATE" ] || fwvars --input "$qshare/edk2-i386-vars.fd" --output "$TEMPLATE" --enroll-generate "innos VM test PK" --sb
            ;;
        arm64)
            CODE=$S/fw/edk2-code.fd
            TEMPLATE=$S/fw/edk2-vars.fd
            if [ ! -f "$CODE" ]; then
                log "Building EDK2 with Secure Boot and TPM support (once)"
                mkdir -p "$S/edk2"
                cp "$here/edk2.sh" "$S/edk2/"
                docker run --rm --platform linux/arm64 -v "$S/edk2":/work debian:sid sh /work/edk2.sh >"$S/logs/edk2.log" 2>&1 ||
                    die "EDK2 didn't build; see $S/logs/edk2.log"
                cp "$S/edk2/vars.fd" "$S/fw/edk2-blank-vars.fd"
                cp "$S/edk2/code.fd" "$CODE"
            fi
            printf '%s' '{"version": 2, "variables": [{"name": "Timeout", "guid": "8be4df61-93ca-11d2-aa0d-00e098032b8c", "attr": 7, "data": "0000"}]}' >"$S/fw/timeout.json"
            [ -f "$TEMPLATE" ] || fwvars --input "$S/fw/edk2-blank-vars.fd" --output "$TEMPLATE" --enroll-generate "innos VM test PK" \
                --add-db "$SHIM_LOCK" "$S/keys/modsign.pem" --sb --set-json "$S/fw/timeout.json"
            ;;
        password)
            CODE=$qshare/edk2-aarch64-code.fd
            TEMPLATE=$qshare/edk2-arm-vars.fd
            [ -f "$CODE" ] || die "$CODE is missing; set QEMU_SHARE to QEMU's firmware directory"
            ;;
        arm64-debian)
            CODE=$S/fw/aavmf-code.fd
            TEMPLATE=$S/fw/aavmf-vars.fd
            [ -f "$CODE" ] || docker run --rm --platform linux/arm64 -v "$S/fw":/fw debian:sid sh -c \
                'apt-get update -qq >/dev/null && apt-get install -y -qq --no-install-recommends qemu-efi-aarch64 >/dev/null &&
                 cp /usr/share/AAVMF/AAVMF_VARS.ms.fd /fw/aavmf-ms-vars.fd && cp /usr/share/AAVMF/AAVMF_CODE.secboot.fd /fw/aavmf-code.fd' ||
                die "couldn't fetch Debian's AAVMF"
            [ -f "$TEMPLATE" ] || fwvars --input "$S/fw/aavmf-ms-vars.fd" --output "$TEMPLATE" --add-db "$SHIM_LOCK" "$S/keys/modsign.pem"
            ;;
    esac
}

patch_copy() {
    local arch=$1
    local image=$S/os-$arch/image
    if [ "$arch" = arm64 ]; then
        perl -pi -e 's/^(\s*)secure_boot=disable$/$1secure_boot=enable/' "$image/base/configure.sh"
        grep -q 'secure_boot=disable' "$image/base/configure.sh" && die "couldn't turn on Secure Boot in the arm64 test copy of configure.sh"
    else
        perl -pi -e 's/^(\s*)console="console=tty0"$/$1console="console=tty0 console=ttyS0,115200"/' "$image/base/configure.sh"
        grep -q 'console=ttyS0' "$image/base/configure.sh" || die "couldn't add a serial console to the amd64 test copy of configure.sh"
    fi
    local serial=ttyAMA0
    [ "$arch" = amd64 ] && serial=ttyS0
    perl -pi -e "s/^(cmdline=\"root=.* console=tty0)\"\$/\$1 console=$serial,115200\"/" "$image/build.sh"
    grep -q "console=$serial" "$image/build.sh" || die "couldn't add a serial console to the installed cmdline in build.sh"
    perl -0pi -e 's|(\nkver=\$\(ls "\$root/lib/modules"[^\n]*\n)|$1if [ -d "\$layer/usr/lib/modules/\$kver" ]; then\n    chroot "\$root" depmod "\$kver"\n    cp "\$root"/usr/lib/modules/"\$kver"/modules.* "\$layer/usr/lib/modules/\$kver/"\nfi\n|' "$image/build.sh"
    grep -q 'depmod' "$image/build.sh" || die "build.sh changed shape; update patch_copy in $0"
}

build() {
    local arch=$1 step=$2
    docker run --rm --privileged --platform "linux/$arch" -v "$S/os-$arch":/os:ro -v "$S/out-$arch":/out -v "$S/keys":/keys:ro \
        -v "$CACHE":/build/cache "innos-vmtest-$arch" "$step" >"$S/logs/$arch-$step.log" 2>&1 ||
        { tail -20 "$S/logs/$arch-$step.log" >&2; die "the $step step failed; see $S/logs/$arch-$step.log"; }
}

put_module() {
    mkdir -p "$1/image/layer/usr/lib/modules/$3/updates"
    cp "$2" "$1/image/layer/usr/lib/modules/$3/updates/tpm_tis.ko"
}

iso() {
    local arch=$1
    local copy=$S/os-$arch out=$S/out-$arch sub="" dev=innos-desktop-dev target=innos-desktop-target
    ISO=$out/innos-desktop-$arch-dev.iso
    if [ $reuse = 1 ] && [ -f "$ISO" ]; then
        ok "reusing $ISO"
        return
    fi
    CACHE=innos-desktop-image-cache
    if [ "$arch" = amd64 ]; then
        sub=/amd64 dev=innos-desktop-dev-amd64 target=innos-desktop-target-amd64 CACHE=innos-desktop-image-cache-amd64
    fi
    [ -x "$repo/image/bin$sub/innos-desktop" ] ||
        die "image/bin$sub has no desktop binaries; run just desktop $([ "$arch" = amd64 ] && echo pc-bins || echo arm-bins) first"

    log "Building the $arch test ISO"
    mkdir -p "$copy/image" "$out"
    local skip=()
    [ "$arch" = arm64 ] && skip=(--exclude /bin/amd64)
    rsync -a --delete --exclude /out --exclude /desktop --exclude /vmtest ${skip[@]+"${skip[@]}"} "$repo/image/" "$copy/image/"
    mkdir -p "$copy/packaging"
    cp "$repo/packaging/packages.json" "$copy/packaging/"
    cp "$S/keys/secure-boot.der" "$copy/image/base/secure-boot.der"
    patch_copy "$arch"

    docker build -q --platform "linux/$arch" -t "$dev" "$repo/docker/desktop" >/dev/null
    docker run --rm --platform "linux/$arch" -v "$repo":/os -v innos-desktop-cargo:/cargo -v "$target":/os/target \
        -v "$copy/image/bin$sub":/vmbin --entrypoint sh "$dev" \
        -c 'cargo build -q --release --locked -p innos-diskd -p innos-unlock && cp target/release/innos-diskd target/release/innos-unlock /vmbin/' >"$S/logs/$arch-diskd.log" 2>&1 ||
        die "innos-diskd and innos-unlock didn't build; see $S/logs/$arch-diskd.log"
    ok "innos-diskd and innos-unlock built from this checkout"
    docker build -q --platform "linux/$arch" -t "innos-vmtest-$arch" "$copy/image" >/dev/null

    local kfile=$out/stage-$arch/kver mods=$S/tpm-module
    if [ "$arch" = arm64 ] && [ -f "$kfile" ] && [ -f "$mods/tpm_tis-$(cat "$kfile").ko" ]; then
        put_module "$copy" "$mods/tpm_tis-$(cat "$kfile").ko" "$(cat "$kfile")"
    fi
    build "$arch" prepare
    if [ "$arch" = arm64 ]; then
        local kver
        kver=$(cat "$kfile")
        if [ ! -f "$copy/image/layer/usr/lib/modules/$kver/updates/tpm_tis.ko" ]; then
            if [ ! -f "$mods/tpm_tis-$kver.ko" ]; then
                log "Building a signed tpm_tis module for $kver"
                mkdir -p "$mods/work"
                cp "$here/tpm-module.sh" "$mods/work/"
                docker run --rm --platform linux/arm64 -v "$mods/work":/work -v "$S/keys":/keys:ro --entrypoint sh "innos-vmtest-$arch" /work/tpm-module.sh "$kver" \
                    >"$S/logs/tpm-module.log" 2>&1 || die "tpm_tis didn't build; see $S/logs/tpm-module.log"
                mv "$mods/work/tpm_tis.ko" "$mods/tpm_tis-$kver.ko"
            fi
            put_module "$copy" "$mods/tpm_tis-$kver.ko" "$kver"
            build "$arch" prepare
        fi
    fi
    build "$arch" finish
    [ -f "$ISO" ] || die "the build didn't produce $ISO"
    ok "$ISO"
}

# Retries connection failures (exit 255), which a slow emulated guest produces while it's still starting.
vssh() {
    local try rc=255
    for try in 1 2 3; do
        ssh -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=10 -o BatchMode=yes \
            -i "$S/keys/ssh" -o IdentitiesOnly=yes -o IdentityAgent=none \
            -o ServerAliveInterval=10 -o ServerAliveCountMax=6 -p "$PORT" root@127.0.0.1 "$@" && return 0 || rc=$?
        [ $rc = 255 ] || return $rc
        sleep 5
    done
    return $rc
}

vm_start() {
    local usb=${1:-}
    rm -f "$D/tpm.sock" "$D/serial.sock" "$D/monitor.sock" "$D/qemu.pid"
    : >"$D/serial.log"
    [ "$TPM" = 0 ] || swtpm socket --tpm2 --tpmstate dir="$D/tpm" --ctrl type=unixio,path="$D/tpm.sock" --terminate --daemon --pid file="$D/swtpm.pid"
    local i
    [ "$TPM" = 0 ] || for i in $(seq 50); do [ -S "$D/tpm.sock" ] && break || sleep 0.1; done
    local cd=()
    [ -n "$usb" ] && cd=(-drive "id=cd,if=none,media=cdrom,readonly=on,file=$usb" -device usb-storage,drive=cd,bootindex=0)
    local machine tpm=(-chardev "socket,id=tpm,path=$D/tpm.sock" -tpmdev emulator,id=tpm0,chardev=tpm)
    if [ "$TPM" = 0 ]; then
        tpm=()
        machine=(qemu-system-aarch64 -M virt
            -drive "if=pflash,format=raw,readonly=on,file=$CODE" -drive "if=pflash,format=raw,file=$D/vars.fd" -device virtio-gpu-pci)
    elif [ "$ARCH" = amd64 ]; then
        machine=(qemu-system-x86_64 -M q35,smm=on -global driver=cfi.pflash01,property=secure,value=on
            -drive "if=pflash,format=raw,unit=0,readonly=on,file=$CODE" -drive "if=pflash,format=raw,unit=1,file=$D/vars.fd"
            -device tpm-crb,tpmdev=tpm0 -device virtio-vga)
    else
        machine=(qemu-system-aarch64 -M virt
            -drive "if=pflash,format=raw,readonly=on,file=$CODE" -drive "if=pflash,format=raw,file=$D/vars.fd"
            -device tpm-tis-device,tpmdev=tpm0,ppi=off -device virtio-gpu-pci)
    fi
    "${machine[@]}" -accel "$ACCEL" -cpu max -smp 4 -m 4096 \
        ${tpm[@]+"${tpm[@]}"} \
        -display none -device qemu-xhci -device usb-kbd ${cd[@]+"${cd[@]}"} \
        -drive "id=disk,if=none,file=$D/disk.qcow2" -device virtio-blk-pci,drive=disk,bootindex=1 \
        -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$PORT-:22" \
        -monitor "unix:$D/monitor.sock,server,nowait" \
        -chardev "socket,id=ser,path=$D/serial.sock,server=on,wait=off,logfile=$D/serial.log" -serial chardev:ser \
        -pidfile "$D/qemu.pid" -daemonize 2>"$D/qemu.log" || { cat "$D/qemu.log" >&2; die "QEMU didn't start"; }
}

vm_kill() {
    [ -f "$D/qemu.pid" ] && kill "$(cat "$D/qemu.pid" 2>/dev/null)" 2>/dev/null || true
    [ -f "$D/swtpm.pid" ] && kill "$(cat "$D/swtpm.pid" 2>/dev/null)" 2>/dev/null || true
    rm -f "$D/qemu.pid" "$D/swtpm.pid"
}

vm_stop() {
    vssh 'systemctl poweroff' >/dev/null 2>&1 || true
    local i
    for i in $(seq 60); do
        [ -f "$D/qemu.pid" ] && kill -0 "$(cat "$D/qemu.pid" 2>/dev/null)" 2>/dev/null || break
        sleep 2
    done
    vm_kill
}

# Prints "ssh" once the system answers, "key" if the initramfs asks for the recovery key, or "password" if it asks for a password.
wait_boot() {
    local deadline=$((SECONDS + $1))
    while [ $SECONDS -lt $deadline ]; do
        tail -c 3000 "$D/serial.log" 2>/dev/null | grep -q "Enter the recovery key" && { echo key; return; }
        tail -c 3000 "$D/serial.log" 2>/dev/null | grep -q "Enter your password" && { echo password; return; }
        vssh true 2>/dev/null && { echo ssh; return; }
        sleep 10
    done
    echo timeout
}

fail() {
    printf '\033[31mFAIL\033[0m %s\n' "$*" >&2
    {
        echo "--- innos-unlock journal"
        vssh 'journalctl -b -u innos-unlock --no-pager -o cat' 2>/dev/null || echo "(not reachable)"
        echo "--- serial tail"
        tail -c 4000 "$D/serial.log" | tr -d '\r' | perl -pe 's/\e\[[0-9;?]*[A-Za-z]//g' | tail -25
    } >&2
    if [ $keep = 1 ]; then
        echo "The VM is still running: ssh -i $S/keys/ssh -p $PORT root@127.0.0.1, monitor at $D/monitor.sock" >&2
    else
        vm_kill
    fi
    exit 1
}

restart() {
    vm_stop
    vm_start
    BOOT=$(wait_boot 900)
}

type_key() {
    python3 - "$D/serial.sock" "${1:-$(cat "$D/recovery.txt")}" <<'EOF'
import socket, sys, time
s = socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
s.sendall(sys.argv[2].encode() + b"\n")
time.sleep(1)
EOF
}

unlock_log() { vssh 'journalctl -b -u innos-unlock --no-pager -o cat'; }
tpm_tokens() { vssh 'cryptsetup luksDump /dev/disk/by-partlabel/innos' | grep -c 'systemd-tpm2' || true; }

expect_tpm_unlock() {
    [ "$BOOT" = ssh ] || fail "$1: the start didn't come up on its own (got: $BOOT)"
    unlock_log | grep -q "the TPM unlocked the disk" || fail "$1: the TPM didn't unlock the disk"
    ok "$1"
}

expect_recovery() {
    [ "$BOOT" = key ] || fail "$1: expected the recovery key prompt (got: $BOOT)"
    type_key
    local deadline=$((SECONDS + 600))
    until vssh true 2>/dev/null; do
        [ $SECONDS -lt $deadline ] || fail "$1: the system didn't come up after the recovery key"
        sleep 10
    done
}

diskd_client() {
    vssh 'cat > /tmp/diskd.pl' <<'EOF'
use strict; use IO::Socket::UNIX;
my $s = IO::Socket::UNIX->new(Peer => "/run/innos/diskd.sock") or die "connect: $!";
print $s $ARGV[0], "\n";
my $line = <$s>; print $line;
EOF
}

install() {
    diskd_client
    vssh "perl /tmp/diskd.pl '$1'" | grep -q '"ok"' || fail "diskd refused the install"
    local status="" deadline=$((SECONDS + 2700))
    while [ $SECONDS -lt $deadline ]; do
        sleep 15
        status=$(vssh "perl /tmp/diskd.pl '{\"type\":\"status\"}'" 2>/dev/null) || continue
        echo "$status" | grep -q '"state":"running"' || break
    done
    python3 - "$status" "$D/recovery.txt" <<'EOF' || fail "the install didn't finish encrypted: $status"
import json, sys
s = json.loads(sys.argv[1])["ok"]
assert s["state"] == "done" and not s["error"] and s["encrypted"] and s["recovery_key"]
open(sys.argv[2], "w").write(s["recovery_key"])
EOF
}

# Calls innos the way the sign-in screen does, over a connection its socket hands out: api <token or -> <method> <path> [body]
api() {
    vssh 'cat > /tmp/api.pl' <<'EOF'
use strict; use IO::Socket::UNIX;
my ($token, $method, $path) = @ARGV;
my $body = do { local $/; <STDIN> } // "";
my $seat = IO::Socket::UNIX->new(Peer => "/run/innos/seat/greeter.sock") or die "connect: $!";
syswrite $seat, "h";
my ($byte, $control) = ("\0", "\0" x 24);
my $iov = pack "P Q", $byte, 1;
my $message = pack "Q Q P Q P Q Q", 0, 0, $iov, 1, $control, 24, 0;
my $recvmsg = `uname -m` =~ /x86_64/ ? 47 : 212;
syscall($recvmsg, fileno($seat), $message, 0) == 1 or die "recvmsg: $!";
open my $http, "+<&=", unpack("x16 i", $control) or die "fd: $!";
my $auth = $token eq "-" ? "" : "Authorization: Bearer $token\r\n";
syswrite $http, "$method /api$path HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n${auth}Content-Type: application/json\r\nContent-Length: " . length($body) . "\r\n\r\n$body";
my $answer = do { local $/; <$http> };
$answer =~ s/^HTTP\S+ (\d+).*?\r\n\r\n//s;
print $answer;
exit($1 < 400 ? 0 : 1);
EOF
    printf '%s' "${4:-}" | vssh "perl /tmp/api.pl '$1' '$2' '$3'"
}

unlock_with() {
    [ "$BOOT" = password ] || fail "$2: expected the password prompt (got: $BOOT)"
    type_key "$1"
    local deadline=$((SECONDS + 300))
    until vssh true 2>/dev/null; do
        [ $SECONDS -lt $deadline ] || fail "$2: the system didn't come up"
        sleep 3
    done
}

signed_in() {
    local i
    for i in $(seq 40); do
        vssh "systemctl is-active --quiet innos-desktop@$1.service" && return 0
        sleep 3
    done
    return 1
}

opens() { printf '%s' "$1" | vssh 'cryptsetup open --test-passphrase --key-file=- /dev/disk/by-partlabel/innos' 2>/dev/null; }
passwords() { vssh 'cryptsetup luksDump --dump-json-metadata /dev/disk/by-partlabel/innos' | grep -c '"type":"innos-password"' || true; }

run_password() {
    local first="first person password" second="second person password" token people bob
    vm_start "$ISO"
    [ "$(wait_boot 900)" = ssh ] || fail "the live USB didn't come up"
    diskd_client
    vssh "perl /tmp/diskd.pl '{\"type\":\"install\",\"disk\":\"/dev/vda\",\"how\":{\"kind\":\"erase\"}}'" | grep -q '"ok"' && {
        sleep 5
        vssh "perl /tmp/diskd.pl '{\"type\":\"status\"}'" | grep -q '"state":"failed"' || fail "an install without a password started"
        vssh 'systemctl restart innos-diskd.socket; systemctl stop innos-diskd.service'
    }
    ok "installing without a TPM needs a password"
    install "{\"type\":\"install\",\"disk\":\"/dev/vda\",\"how\":{\"kind\":\"erase\"},\"password\":\"$first\",\"keyboard\":\"fr\"}"
    ok "install encrypts with the password"

    restart
    unlock_with "$first" "first start"
    unlock_log | grep -q "keyboard layout didn't load" && fail "the keyboard layout didn't load: $(unlock_log)"
    vssh 'grep -q "XKBLAYOUT=\"fr\"" /etc/default/keyboard' || fail "the keyboard layout wasn't saved"
    vssh 'test ! -e /run/innos/disk-not-sealed && test -e /run/innos/disk-by-password' || fail "the start didn't count as unlocked by password"
    vssh 'for map in /usr/share/innos/keymaps/*.map; do loadkeys -q -u -C /dev/tty0 "$map" || { echo "$map"; exit 1; }; done; loadkeys -q -u -C /dev/tty0 /usr/share/innos/keymaps/fr.map' ||
        fail "a keyboard layout doesn't load"
    ok "the password unlocks the disk, on the chosen keyboard layout"

    local i
    for i in $(seq 40); do api - GET /desktop/disk-password | grep -q waiting && break || sleep 3; done
    api - GET /desktop/disk-password | grep -q '"waiting":true' || fail "setup didn't get the password"
    vssh 'test ! -e /run/innos/disk-password' || fail "the typed password was left behind"
    token=$(api - POST /setup '{"username":"ada"}' | python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])') || fail "setup didn't use the password"
    [ "$(passwords)" = 1 ] || fail "setup left $(passwords) passwords on the disk"
    api "$token" POST /people "{\"username\":\"bob\",\"password\":\"$second\",\"role\":\"standard\",\"confirm\":\"$first\"}" || fail "couldn't add bob"
    [ "$(passwords)" = 2 ] || fail "adding a person didn't add their password to the disk"
    ok "each person's password unlocks the disk"

    restart
    unlock_with "$second" "start as the second person"
    signed_in bob || fail "unlocking didn't sign bob in"
    ok "unlocking signs that person in"

    restart
    [ "$BOOT" = password ] || fail "expected the password prompt (got: $BOOT)"
    type_key
    i=0
    until vssh true 2>/dev/null; do i=$((i + 1)); [ $i -lt 60 ] || fail "the recovery key didn't unlock the disk"; sleep 3; done
    vssh 'test ! -e /run/innos/disk-password' || fail "the recovery key was treated as a password"
    ok "the recovery key still unlocks the disk"

    token=$(api - POST /login "{\"username\":\"ada\",\"password\":\"$first\"}" | python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])') || fail "ada can't sign in"
    people=$(api "$token" GET /people)
    bob=$(printf '%s' "$people" | python3 -c 'import json,sys; print(next(p["id"] for p in json.load(sys.stdin)["people"] if p["name"] == "bob"))') || fail "bob isn't listed: $people"
    api "$token" DELETE "/people/$bob" || fail "couldn't remove bob"
    opens "$second" && fail "bob's password still unlocks the disk after removing bob"
    opens "$first" || fail "ada's password stopped unlocking the disk"
    ok "removing a person stops their password unlocking the disk"

    api "$token" PUT /machine '{"keyboard":"de"}' || fail "couldn't change the keyboard"
    vssh 'cryptsetup luksDump --dump-json-metadata /dev/disk/by-partlabel/innos' | grep -q '"layout":"de"' || fail "changing the keyboard didn't reach the unlock screen"
    ok "changing the keyboard layout changes the unlock screen"
    vm_stop
}

run() {
    local platform=$1
    TPM=1
    D=$S/vm-$platform
    case $platform in
        x86) ARCH=amd64 PORT=2231 ;;
        arm64) ARCH=arm64 PORT=2232 ;;
        arm64-debian) ARCH=arm64 PORT=2233 ;;
        password) ARCH=arm64 PORT=2234 TPM=0 ;;
    esac
    ISO=$S/out-$ARCH/innos-desktop-$ARCH-dev.iso
    log "$platform"
    firmware "$platform"
    [ -f "$D/qemu.pid" ] && vm_kill
    rm -rf "$D"
    mkdir -p "$D/tpm"
    if [ "$platform" = password ]; then
        cp "$TEMPLATE" "$D/vars.fd"
        chmod u+w "$D/vars.fd"
        qemu-img create -q -f qcow2 "$D/disk.qcow2" 40G
        [ "$(uname -sm)" = "Darwin arm64" ] && ACCEL=hvf
        run_password
        return
    fi
    # MokManager needs typing at the console, so the MOK is enrolled into the firmware variables directly.
    fwvars --input "$TEMPLATE" --output "$D/vars.fd" --add-mok "$SHIM_LOCK" "$S/keys/secure-boot.der"
    qemu-img create -q -f qcow2 "$D/disk.qcow2" 40G

    vm_start "$ISO"
    [ "$(wait_boot 900)" = ssh ] || fail "the live USB didn't come up"
    vssh 'mokutil --sb-state' | grep -q "SecureBoot enabled" || fail "Secure Boot is off on the live USB"
    vssh 'test -e /dev/tpmrm0' || fail "the live USB has no TPM"
    ok "live USB starts with Secure Boot and a TPM"

    install '{"type":"install","disk":"/dev/vda","how":{"kind":"erase"}}'
    [ "$(vssh 'cryptsetup luksDump /dev/vda3' | grep -c systemd-tpm2)" = 1 ] || fail "the install didn't seal to the TPM"
    vssh 'mkdir -p /tmp/xb && mount -o ro /dev/vda2 /tmp/xb && ls /tmp/xb/EFI/Linux/*.efi >/dev/null; r=$?; umount /tmp/xb; exit $r' ||
        fail "the UKI isn't on the XBOOTLDR partition"
    ok "install encrypts and seals to the predicted values"

    restart
    expect_tpm_unlock "first start unlocks with the TPM"

    local i blessed=0
    for i in $(seq 30); do
        vssh 'ls /boot/EFI/Linux' | grep -q '^innos-[^+]*\.efi$' && { blessed=1; break; }
        sleep 10
    done
    [ $blessed = 1 ] || fail "the start wasn't blessed"
    ok "the start is blessed"

    cp "$D/recovery.txt" "$D/recovery.old"
    vssh 'systemctl start innos-recovery-key.service; cat /run/innos/recovery-key.json; rm -f /run/innos/recovery-key.json' >"$D/replaced.json" || true
    python3 - "$D/replaced.json" "$D/recovery.txt" <<'EOF' || fail "replacing the recovery key failed: $(cat "$D/replaced.json")"
import json, sys
key = json.load(open(sys.argv[1]))["key"]
assert len(key.split("-")) == 8, key
open(sys.argv[2], "w").write(key)
EOF
    vssh 'cryptsetup open --test-passphrase --key-file=- /dev/vda3' <"$D/recovery.old" && fail "the old recovery key still works"
    vssh 'cryptsetup open --test-passphrase --key-file=- /dev/vda3' <"$D/recovery.txt" || fail "the new recovery key doesn't work"
    ok "the recovery key can be replaced on a running install"

    restart
    expect_tpm_unlock "second start unlocks with the TPM"

    vssh 'u=$(ls /boot/EFI/Linux/*.efi) && mkdir -p "$u.extra.d" && echo hello > "$u.extra.d/evil.cred" && sync'
    restart
    expect_recovery "start with a boot credential"
    unlock_log | grep -q "the TPM didn't unlock the disk" || fail "the tampered start didn't try the TPM"
    unlock_log | grep -q "isn't sealed to this computer's TPM" || fail "the tampered start was resealed"
    [ "$(tpm_tokens)" = 1 ] || fail "the TPM slot didn't survive the tampered start"
    ok "a start with a boot credential needs the recovery key and isn't resealed"
    vssh 'rm -r /boot/EFI/Linux/*.extra.d && sync'

    restart
    expect_tpm_unlock "the next clean start unlocks with the TPM"

    vssh 'test -e /run/innos/recovery-key-used' || fail "a later start forgot that the recovery key was used"
    cp "$D/recovery.txt" "$D/recovery.old"
    vssh 'r=/run/innos/recovery-key; echo "{\"step\":\"offer\"}" > $r-request.json; systemctl start innos-recovery-key.service; cat $r.json; rm -f $r.json' >"$D/replaced.json" || true
    local id
    id=$(python3 - "$D/replaced.json" "$D/recovery.txt" <<'EOF'
import json, sys
reply = json.load(open(sys.argv[1]))
open(sys.argv[2], "w").write(reply["key"])
print(reply["id"])
EOF
    ) || fail "offering a new recovery key failed: $(cat "$D/replaced.json")"
    vssh 'cryptsetup open --test-passphrase --key-file=- /dev/vda3' <"$D/recovery.old" || fail "the used recovery key stopped working before the new one was confirmed"
    vssh "r=/run/innos/recovery-key; echo '{\"step\":\"confirm\",\"id\":\"$id\"}' > \$r-request.json; systemctl start innos-recovery-key.service && rm -f \$r.json" || fail "the new recovery key couldn't be confirmed"
    vssh 'cryptsetup open --test-passphrase --key-file=- /dev/vda3' <"$D/recovery.old" && fail "the used recovery key still works"
    vssh 'cryptsetup open --test-passphrase --key-file=- /dev/vda3' <"$D/recovery.txt" || fail "the confirmed recovery key doesn't work"
    vssh 'test ! -e /run/innos/recovery-key-used' || fail "the recovery key still counts as used"
    ok "a used recovery key is replaced once the new one is confirmed"

    vm_stop
    rm -rf "$D/tpm"
    mkdir -p "$D/tpm"
    vm_start
    BOOT=$(wait_boot 900)
    expect_recovery "start with a cleared TPM"
    unlock_log | grep -q "isn't sealed to this computer's TPM" && fail "the recovery start didn't reseal: $(unlock_log | grep "isn't sealed")"
    [ "$(tpm_tokens)" = 1 ] || fail "the recovery start left $(tpm_tokens) TPM slots"
    restart
    expect_tpm_unlock "a cleared TPM is resealed after the recovery key"

    vm_stop
}

keys
arches=()
for p in "${platforms[@]}"; do
    case $p in x86) a=amd64 ;; *) a=arm64 ;; esac
    case " ${arches[*]+${arches[*]}} " in *" $a "*) ;; *) arches+=("$a") ;; esac
done
for a in "${arches[@]}"; do iso "$a"; done

results=()
failed=0
for p in "${platforms[@]}"; do
    set +e
    (
        set -e
        run "$p"
    )
    rc=$?
    set -e
    if [ $rc = 0 ]; then results+=("PASS  $p"); else results+=("FAIL  $p  (logs in $S/vm-$p)") && failed=1; fi
done
log "Results"
printf '    %s\n' "${results[@]}" >&2
exit $failed
