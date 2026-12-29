CREATE TABLE service_cookies (
    visit_hash BLOB NOT NULL,
    name TEXT NOT NULL,
    path TEXT NOT NULL,
    value TEXT NOT NULL,
    expires_at INTEGER,
    PRIMARY KEY (visit_hash, name, path)
) STRICT;
