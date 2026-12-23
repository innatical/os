FROM debian:sid
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends linux-image-arm64 initramfs-tools systemd-sysv udev dbus dbus-user-session libpam-systemd openssh-server apparmor python3 python3-dbus python3-gi strace procps iproute2 podman crun uidmap passt sudo libfuse3-4 squashfs-tools curl ca-certificates util-linux btrfs-progs fsverity cron nftables systemd-resolved xdg-dbus-proxy bubblewrap gdb
RUN printf 'virtio_blk\nvirtio_pci\nbtrfs\next4\nvirtio_net\n' >> /etc/initramfs-tools/modules && update-initramfs -u \
 && useradd -m -s /bin/bash -u 1000 -G video,input sam && mkdir -p /root/.ssh /home/sam/Documents /home/sam/Downloads /home/sam/.config/other-app \
 && echo 'sam ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/sam && printf '[Match]\nName=en*\n[Network]\nDHCP=yes\n' > /etc/systemd/network/en.network && systemctl enable systemd-networkd systemd-resolved \
 && echo secret-doc > /home/sam/Documents/taxes.txt && echo secret-token > /home/sam/.config/other-app/token && chown -R sam /home/sam \
 && ssh-keygen -A && mkdir -p /var/lib/systemd/linger && touch /var/lib/systemd/linger/sam
RUN echo '/dev/vda / btrfs rw 0 0' > /etc/fstab && chmod 700 /root/.ssh
