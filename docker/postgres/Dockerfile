ARG BASE
FROM ${BASE}
ARG PGVECTOR
ARG PGBOUNCER
ARG POSTGIS=""
# Marked trusted so a database's owner can create them without being a superuser.
RUN set -eu; \
    before="$(postgres --version)"; \
    extensions="/usr/share/postgresql/$PG_MAJOR/extension"; \
    apt-get update; \
    apt-get install -y --no-install-recommends "postgresql-$PG_MAJOR-pgvector=$PGVECTOR" "pgbouncer=$PGBOUNCER" \
        ${POSTGIS:+"postgresql-$PG_MAJOR-postgis-3=$POSTGIS"}; \
    rm -rf /var/lib/apt/lists/*; \
    test "$(postgres --version)" = "$before"; \
    echo "trusted = true" >> "$extensions/vector.control"; \
    [ -z "$POSTGIS" ] || echo "trusted = true" >> "$extensions/postgis.control"
