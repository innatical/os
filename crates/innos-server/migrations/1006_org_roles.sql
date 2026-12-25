CREATE TABLE org_roles (
    id TEXT PRIMARY KEY,
    organization TEXT NOT NULL,
    name TEXT NOT NULL,
    everyone INTEGER NOT NULL
) STRICT;

CREATE TABLE org_people (
    account_id TEXT PRIMARY KEY,
    roles TEXT NOT NULL
) STRICT;
