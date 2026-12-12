CREATE TABLE app_installs (
    name TEXT PRIMARY KEY,
    version TEXT NOT NULL,
    port INTEGER NOT NULL,
    secrets TEXT NOT NULL DEFAULT '{}'
);
