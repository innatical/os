FROM innos-confine-vm
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends libseat1 libinput10 adwaita-icon-theme hicolor-icon-theme xdg-desktop-portal xdg-desktop-portal-gtk \
    libegl-mesa0 libegl1 libgl1-mesa-dri libgles2 libgbm1 libvulkan1 mesa-vulkan-drivers libxkbcommon0 libwayland-client0 libfontconfig1 libfreetype6 libsystemd0 fonts-dejavu-core pipewire gir1.2-gtk-4.0 xkb-data libnss3 libnotify4 libsecret-1-0 flatpak libglib2.0-bin
RUN printf 'virtio_gpu\nvirtio_input\nevdev\n' >> /etc/initramfs-tools/modules && update-initramfs -u \
 && useradd -m -s /bin/bash -G video,input,render innos && systemctl set-default graphical.target
