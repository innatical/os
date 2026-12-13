CREATE TABLE users (
    id TEXT PRIMARY KEY,
    username TEXT NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT NOT NULL,
    role TEXT NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE sessions (
    token_hash BLOB PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL,
    media_hash BLOB
) STRICT;

CREATE INDEX sessions_expires_at ON sessions (expires_at);
CREATE UNIQUE INDEX sessions_media_hash ON sessions (media_hash);

CREATE TABLE settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    mode TEXT NOT NULL CHECK (mode IN ('setup', 'local', 'cloud')),
    linux_user TEXT
) STRICT;

CREATE TABLE home_layouts (
    user_id TEXT PRIMARY KEY,
    layout TEXT NOT NULL
) STRICT;

CREATE TABLE windows (
    user_id TEXT PRIMARY KEY,
    session TEXT NOT NULL
) STRICT;

CREATE TABLE looks (
    user_id TEXT PRIMARY KEY,
    look TEXT NOT NULL
) STRICT;

CREATE TABLE vaults (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    owner TEXT NOT NULL,
    check_hash BLOB NOT NULL,
    created_at INTEGER NOT NULL,
    admins TEXT
) STRICT;

CREATE TABLE vault_holders (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    public_key BLOB NOT NULL,
    added_at INTEGER NOT NULL,
    node TEXT
) STRICT;

CREATE TABLE vault_keys (
    id TEXT PRIMARY KEY,
    vault_id TEXT NOT NULL,
    holder_id TEXT NOT NULL,
    sealed BLOB NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX vault_keys_holder ON vault_keys (holder_id);

CREATE TABLE secrets (
    id TEXT PRIMARY KEY,
    vault_id TEXT NOT NULL,
    lookup BLOB NOT NULL,
    sealed BLOB NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE INDEX secrets_vault ON secrets (vault_id, lookup);

CREATE TABLE vault_cloud (
    id TEXT PRIMARY KEY,
    vault_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    key_hash BLOB NOT NULL,
    synced_at INTEGER NOT NULL
) STRICT;

CREATE TABLE cloud_accounts (
    user_id TEXT PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    email TEXT NOT NULL,
    picture TEXT,
    refresh_token TEXT NOT NULL,
    signed_in_at INTEGER NOT NULL,
    refreshed_at INTEGER NOT NULL
) STRICT;

CREATE TABLE update_schedule (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    enabled INTEGER NOT NULL,
    hour INTEGER NOT NULL CHECK (hour BETWEEN 0 AND 23),
    security_only INTEGER NOT NULL,
    reboot INTEGER NOT NULL,
    days INTEGER NOT NULL DEFAULT 2,
    wait_days INTEGER NOT NULL DEFAULT 2,
    rolling_wait_days INTEGER NOT NULL DEFAULT 7,
    security_daily INTEGER NOT NULL DEFAULT 1
) STRICT;
