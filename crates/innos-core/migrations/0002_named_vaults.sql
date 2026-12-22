CREATE TABLE named_vaults (
    name TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    members TEXT NOT NULL,
    deploys INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;
