CREATE TABLE members (
    email TEXT PRIMARY KEY COLLATE NOCASE,
    account_id TEXT UNIQUE,
    role TEXT NOT NULL,
    linux_user TEXT NOT NULL,
    invited_at INTEGER NOT NULL
) STRICT;

ALTER TABLE visits ADD COLUMN account_id TEXT;
ALTER TABLE visits ADD COLUMN auth_at INTEGER;
