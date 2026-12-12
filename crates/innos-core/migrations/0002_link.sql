CREATE TABLE link (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    server_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    account_email TEXT NOT NULL,
    address TEXT NOT NULL,
    linked_at INTEGER NOT NULL
) STRICT;
