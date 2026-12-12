CREATE TABLE settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    mode TEXT NOT NULL CHECK (mode IN ('setup', 'local', 'cloud'))
) STRICT;
