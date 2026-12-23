# Boots a Docker image in QEMU on an arm64 Mac, with Debian's kernel. Source it after setting `work`, `port` and `image`.
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
mkdir -p "$work"; work=$(cd "$work" && pwd)
[ -f "$work/key" ] || ssh-keygen -q -t ed25519 -N '' -f "$work/key"
to=(-q -i "$work/key" -o IdentitiesOnly=yes -o IdentityAgent=none -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=3)
in_vm() { ssh "${to[@]}" -p "$port" root@127.0.0.1 "$@"; }

# disk <folder with the Dockerfile>: only made again when the image or this file changed.
disk() {
    docker build -q -t "$image" "$1" >"$work/id.new"
    if [ ! -f "$work/disk.img" ] || ! cmp -s "$work/id.new" "$work/id" || [ "${BASH_SOURCE[0]}" -nt "$work/disk.img" ]; then
        local box; box=$(docker create "$image")
        docker export "$box" | docker run --rm -i -v "$work":/out --entrypoint sh innos-confine-vm -ec '
            mkdir /r; tar -C /r -xf -; install -D -m 600 /out/key.pub /r/root/.ssh/authorized_keys; rm -f /r/etc/resolv.conf /r/.dockerenv; echo "nameserver 127.0.0.53" > /r/etc/resolv.conf
            cp /r/boot/vmlinuz-* /out/vmlinuz; cp /r/boot/initrd.img-* /out/initrd
            rm -f /out/disk.img; truncate -s 6G /out/new.img; mkfs.btrfs -q -f --rootdir /r /out/new.img; mv /out/new.img /out/disk.img'
        docker rm "$box" >/dev/null
        mv "$work/id.new" "$work/id"
    fi
}

# boot [more QEMU options]: every start is from a fresh disk.
boot() {
    qemu-img create -q -f qcow2 -b "$work/disk.img" -F raw "$work/run-$port.qcow2"
    qemu-system-aarch64 -M virt -accel hvf -cpu host -smp 4 -m 3G -display none -serial "file:$work/serial-$port.log" -kernel "$work/vmlinuz" -initrd "$work/initrd" \
        -append "root=/dev/vda rootfstype=btrfs rw console=ttyAMA0 quiet" -drive "file=$work/run-$port.qcow2,if=virtio" \
        -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$port-:22" "$@" &
    vm=$!
    trap 'kill $vm; wait $vm 2>/dev/null || true; rm -f "$work/run-$port.qcow2" "${qmp:-}"' EXIT
    for _ in $(seq 60); do in_vm true && return; sleep 1; done
    echo "the VM didn't start; see $work/serial-$port.log" >&2; exit 1
}
