CREATE TABLE update_schedule (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    enabled INTEGER NOT NULL,
    hour INTEGER NOT NULL CHECK (hour BETWEEN 0 AND 23),
    security_only INTEGER NOT NULL,
    reboot INTEGER NOT NULL
) STRICT;
