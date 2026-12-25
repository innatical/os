ARG BASE=innos-drill-base
FROM ${BASE}
RUN apk add --no-cache iproute2-tc=7.0.0-r0 e2fsprogs=1.47.4-r0 e2fsprogs-extra=1.47.4-r0 \
    blkid=2.42.3-r1 findmnt=2.42.3-r1 coreutils=9.11-r0
COPY --chmod=755 drill-start.sh /usr/local/bin/drill-start
ENTRYPOINT ["drill-start"]
