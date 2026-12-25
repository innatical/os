ARG BASE
FROM ${BASE}
ARG PGVECTOR
ARG POSTGIS
ARG OLDER
RUN set -eu; \
    before="$(postgres --version)"; \
    packages=""; \
    for major in $PG_MAJOR $OLDER; do \
        packages="$packages postgresql-$major-pgvector=$PGVECTOR postgresql-$major-postgis-3=$POSTGIS"; \
        [ "$major" = "$PG_MAJOR" ] || packages="$packages postgresql-$major"; \
    done; \
    apt-get update; \
    apt-get install -y --no-install-recommends $packages; \
    rm -rf /var/lib/apt/lists/*; \
    test "$(postgres --version)" = "$before"; \
    for major in $PG_MAJOR $OLDER; do \
        for extension in vector postgis; do \
            echo "trusted = true" >> "/usr/share/postgresql/$major/extension/$extension.control"; \
        done; \
    done
