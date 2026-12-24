ARG BASE
FROM ${BASE}
ARG PGVECTOR
# Marked trusted so a database's owner can create it without being a superuser.
RUN set -eu; \
    before="$(postgres --version)"; \
    apt-get update; \
    apt-get install -y --no-install-recommends "postgresql-$PG_MAJOR-pgvector=$PGVECTOR"; \
    rm -rf /var/lib/apt/lists/*; \
    test "$(postgres --version)" = "$before"; \
    echo "trusted = true" >> "/usr/share/postgresql/$PG_MAJOR/extension/vector.control"
