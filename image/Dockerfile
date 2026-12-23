FROM debian:sid@sha256:06889db0e48042b40d026b4505858812e4cb29f5cf7822189bb5be6522b4bee0
ARG TARGETARCH
RUN case "$TARGETARCH" in \
        amd64) boot="grub-efi-amd64-bin grub-pc-bin syslinux syslinux-common isolinux" ;; \
        *) boot="grub-efi-arm64-bin" ;; \
    esac && \
    apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        live-build debootstrap xorriso squashfs-tools mtools dosfstools ca-certificates $boot \
        systemd systemd-ukify systemd-tpm python3-pefile sbsigntool openssl console-setup \
    && rm -rf /var/lib/apt/lists/*
COPY build.sh /usr/local/bin/build-image
ENTRYPOINT ["build-image"]
