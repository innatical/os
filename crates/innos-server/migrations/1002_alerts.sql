CREATE TABLE alerts (
    id TEXT PRIMARY KEY,
    key TEXT NOT NULL,
    kind TEXT NOT NULL,
    severity TEXT NOT NULL,
    title TEXT NOT NULL,
    text TEXT NOT NULL,
    service TEXT,
    server TEXT,
    raised_at INTEGER NOT NULL,
    resolved_at INTEGER,
    dismissed_at INTEGER,
    sent INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX alerts_active ON alerts (key) WHERE resolved_at IS NULL;
CREATE INDEX alerts_unsent ON alerts (sent);

CREATE TABLE alert_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    webhook TEXT NOT NULL
) STRICT;
