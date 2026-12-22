CREATE TABLE keyrings (
    user_id TEXT PRIMARY KEY,
    public_key BLOB NOT NULL,
    ring BLOB NOT NULL,
    password_salt BLOB,
    password_ring BLOB,
    cloud_id TEXT NOT NULL,
    cloud_account TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE locked_vaults (
    id TEXT PRIMARY KEY,
    owner TEXT,
    named TEXT,
    rotate INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX locked_vaults_owner ON locked_vaults (owner) WHERE owner IS NOT NULL;
CREATE UNIQUE INDEX locked_vaults_named ON locked_vaults (named) WHERE named IS NOT NULL;

CREATE TABLE locked_keys (
    id TEXT PRIMARY KEY,
    vault_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    sealed BLOB NOT NULL
) STRICT;

CREATE INDEX locked_keys_vault ON locked_keys (vault_id);

CREATE TABLE locked_items (
    id TEXT PRIMARY KEY,
    vault_id TEXT NOT NULL,
    item TEXT NOT NULL,
    sealed BLOB NOT NULL,
    updated_at INTEGER NOT NULL,
    updated_by TEXT NOT NULL
) STRICT;

CREATE INDEX locked_items_vault ON locked_items (vault_id);
