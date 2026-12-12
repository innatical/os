CREATE TABLE cloud_accounts (
    user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    email TEXT NOT NULL,
    picture TEXT,
    refresh_token TEXT NOT NULL,
    signed_in_at INTEGER NOT NULL,
    refreshed_at INTEGER NOT NULL
) STRICT;
