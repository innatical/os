CREATE TABLE link (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    server_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    account_email TEXT NOT NULL,
    address TEXT NOT NULL,
    linked_at INTEGER NOT NULL,
    access INTEGER NOT NULL DEFAULT 0,
    local INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE members (
    email TEXT PRIMARY KEY COLLATE NOCASE,
    account_id TEXT UNIQUE,
    role TEXT NOT NULL,
    linux_user TEXT NOT NULL,
    invited_at INTEGER NOT NULL
) STRICT;

CREATE TABLE visits (
    token_hash BLOB PRIMARY KEY,
    host TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    account_id TEXT,
    auth_at INTEGER
) STRICT;

CREATE TABLE dev_tokens (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    token_hash BLOB NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER
) STRICT;

CREATE TABLE file_passwords (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    username TEXT NOT NULL,
    name TEXT NOT NULL,
    password_hash BLOB NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER
) STRICT;

CREATE TABLE service_access (
    name TEXT PRIMARY KEY,
    port INTEGER,
    public INTEGER NOT NULL DEFAULT 0,
    local INTEGER NOT NULL DEFAULT 0,
    embed INTEGER NOT NULL DEFAULT 0,
    secure_port INTEGER,
    screen TEXT
) STRICT;

CREATE TABLE service_installs (
    name TEXT PRIMARY KEY,
    version TEXT NOT NULL,
    port INTEGER NOT NULL,
    secrets TEXT NOT NULL DEFAULT '{}',
    settings TEXT NOT NULL DEFAULT '{}'
);

CREATE TABLE deployed (
    name TEXT PRIMARY KEY,
    background INTEGER NOT NULL DEFAULT 0,
    revision TEXT
) STRICT;

CREATE TABLE backup_schedule (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    enabled INTEGER NOT NULL,
    hour INTEGER NOT NULL CHECK (hour BETWEEN 0 AND 23),
    copies INTEGER NOT NULL DEFAULT 2,
    policy TEXT
) STRICT;

CREATE TABLE backup_service_policies (
    service TEXT PRIMARY KEY,
    policy TEXT NOT NULL
) STRICT;

CREATE TABLE backup_target (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    endpoint TEXT NOT NULL,
    region TEXT NOT NULL,
    bucket TEXT NOT NULL,
    prefix TEXT NOT NULL,
    path_style INTEGER NOT NULL
) STRICT;
