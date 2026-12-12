CREATE TABLE deployed (
    name TEXT PRIMARY KEY,
    service INTEGER NOT NULL DEFAULT 0,
    revision TEXT
) STRICT;
