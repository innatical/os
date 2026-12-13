ALTER TABLE backup_schedule ADD COLUMN policy TEXT;

CREATE TABLE backup_app_policies (
    app TEXT PRIMARY KEY,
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
