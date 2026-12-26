FROM debian:sid@sha256:b0f6e1fc2c96ae35458c7cb139100f2453c68977d8962bf7d25b0ab06dea6225
COPY base/snapshot /etc/debian-snapshot
RUN printf 'Types: deb\nURIs: http://snapshot.debian.org/archive/debian/%s\nSuites: sid\nComponents: main\nCheck-Valid-Until: no\nSigned-By: /usr/share/keyrings/debian-archive-keyring.pgp\n' "$(cat /etc/debian-snapshot)" > /etc/apt/sources.list.d/debian.sources && \
    echo 'Acquire::Retries "5";' > /etc/apt/apt.conf.d/80-retries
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
