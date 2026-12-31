ARG IMAGE=innos-drill
FROM ${IMAGE} AS built

FROM docker:29-cli AS docker

FROM debian:trixie
RUN apt-get update -q \
    && DEBIAN_FRONTEND=noninteractive apt-get install -yq --no-install-recommends \
        systemd systemd-sysv dbus docker.io iptables nftables iproute2 ca-certificates procps curl openssl \
    && rm -rf /var/lib/apt/lists/*
RUN systemctl mask systemd-firstboot.service getty.target systemd-logind.service systemd-networkd-wait-online.service
COPY --from=docker /usr/local/bin/docker /usr/local/bin/docker
COPY --from=docker /usr/local/libexec/docker/cli-plugins /usr/local/libexec/docker/cli-plugins
COPY innos.service /etc/systemd/system/innos.service
RUN systemctl enable docker innos
COPY --from=built /usr/local/bin/innos /usr/local/bin/inn /usr/local/bin/
STOPSIGNAL SIGRTMIN+3
ENTRYPOINT ["/lib/systemd/systemd"]
