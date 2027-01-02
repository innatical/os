CREATE TABLE vault_changes (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    count INTEGER NOT NULL
) STRICT;

INSERT INTO vault_changes (id, count) VALUES (1, 0);

CREATE TRIGGER vaults_added AFTER INSERT ON vaults BEGIN UPDATE vault_changes SET count = count + 1; END;
CREATE TRIGGER vaults_changed AFTER UPDATE ON vaults BEGIN UPDATE vault_changes SET count = count + 1; END;
CREATE TRIGGER vaults_removed AFTER DELETE ON vaults BEGIN UPDATE vault_changes SET count = count + 1; END;
CREATE TRIGGER secrets_added AFTER INSERT ON secrets BEGIN UPDATE vault_changes SET count = count + 1; END;
CREATE TRIGGER secrets_changed AFTER UPDATE ON secrets BEGIN UPDATE vault_changes SET count = count + 1; END;
CREATE TRIGGER secrets_removed AFTER DELETE ON secrets BEGIN UPDATE vault_changes SET count = count + 1; END;
