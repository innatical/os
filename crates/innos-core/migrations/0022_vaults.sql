CREATE TABLE vaults (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    owner TEXT NOT NULL,
    check_hash BLOB NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE vault_holders (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    public_key BLOB NOT NULL,
    added_at INTEGER NOT NULL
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
