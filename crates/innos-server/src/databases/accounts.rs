use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{Database, Engine};

const MARK: &str = "innos login";
const BUILT_IN: &[&str] = &[
    "app",
    "postgres",
    "template0",
    "template1",
    "mysql",
    "sys",
    "information_schema",
    "performance_schema",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Full,
    Read,
}

impl Access {
    fn word(self) -> &'static str {
        match self {
            Access::Full => "full",
            Access::Read => "read",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    pub name: String,
    pub password: String,
    pub database: String,
    pub access: Access,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wanted {
    pub databases: BTreeSet<String>,
    pub logins: Vec<Login>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Inventory {
    pub logins: BTreeMap<String, (String, Access)>,
    pub databases: BTreeSet<String>,
}

fn quote(text: &str) -> String {
    text.replace('\'', "''")
}

fn mark(login: &Login) -> String {
    format!("{MARK} {} {}", login.database, login.access.word())
}

fn read_mark(text: &str) -> Option<(String, Access)> {
    let rest = text.split(MARK).nth(1)?;
    let mut words = rest.split(|c: char| c.is_whitespace() || c == '"');
    let mut next = || words.find(|w| !w.is_empty());
    let database = next()?.to_owned();
    let access = match next()? {
        "full" => Access::Full,
        "read" => Access::Read,
        _ => return None,
    };
    Some((database, access))
}

impl Wanted {
    pub fn valid(&self) -> bool {
        let named = |name: &str| {
            crate::services::valid_name(name) && !super::RESERVED.contains(&name) && name.len() <= 63
        };
        self.databases.len() <= 200
            && self.logins.len() <= 200
            && self.databases.iter().all(|d| named(d))
            && self.logins.iter().all(|l| {
                named(&l.name)
                    && self.databases.contains(&l.database)
                    && (16..=128).contains(&l.password.len())
                    && l.password.bytes().all(|b| b.is_ascii_alphanumeric())
                    && (l.name != l.database || l.access == Access::Full)
            })
    }

    pub fn unused(&self, found: &Inventory) -> Vec<String> {
        found
            .databases
            .iter()
            .filter(|d| !self.databases.contains(*d) && !BUILT_IN.contains(&d.as_str()))
            .cloned()
            .collect()
    }
}

impl Database {
    pub fn inventory_script(&self) -> Option<String> {
        match self.engine {
            Engine::Postgres => Some(format!(
                "psql -U app -d app -h /var/run/postgresql -AtX -F '|' -c \"\
                 select 'login', rolname, shobj_description(oid, 'pg_authid') from pg_roles \
                 where shobj_description(oid, 'pg_authid') like '{MARK} %' \
                 union all select 'database', datname, '' from pg_database\""
            )),
            Engine::Mysql => Some(format!(
                "mysql -uroot -p\"$MYSQL_ROOT_PASSWORD\" -N -B -e \"\
                 select concat('login|', USER, '|', ATTRIBUTE) from information_schema.USER_ATTRIBUTES \
                 where HOST = '%' and ATTRIBUTE like '%{MARK} %'; \
                 select concat('database|', SCHEMA_NAME, '|') from information_schema.SCHEMATA\" 2>/dev/null"
            )),
            Engine::Redis => None,
        }
    }

    pub fn parse_inventory(&self, output: &str) -> Inventory {
        let mut found = Inventory::default();
        for line in output.lines() {
            let mut parts = line.splitn(3, '|');
            match (parts.next(), parts.next(), parts.next()) {
                (Some("login"), Some(name), Some(note)) => {
                    if let Some(mark) = read_mark(note) {
                        found.logins.insert(name.to_owned(), mark);
                    }
                }
                (Some("database"), Some(name), _) => {
                    found.databases.insert(name.to_owned());
                }
                _ => {}
            }
        }
        found
    }

    pub fn accounts_script(&self, wanted: &Wanted, found: &Inventory) -> Option<(String, String)> {
        match self.engine {
            Engine::Postgres => Some((
                "psql -U app -d app -h /var/run/postgresql -X -q -v ON_ERROR_STOP=1 -f -".into(),
                postgres(wanted, found),
            )),
            Engine::Mysql => Some((
                "mysql -uroot -p\"$MYSQL_ROOT_PASSWORD\" --batch".into(),
                mysql(wanted, found),
            )),
            Engine::Redis => None,
        }
    }
}

fn postgres(wanted: &Wanted, found: &Inventory) -> String {
    let logins: BTreeSet<&str> = wanted.logins.iter().map(|l| l.name.as_str()).collect();
    let mut sql = String::from("REVOKE ALL ON DATABASE app FROM PUBLIC;\n");
    for database in &wanted.databases {
        let d = quote(database);
        sql.push_str(&format!(
            "SELECT format('CREATE ROLE %I NOLOGIN', '{d}') WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = '{d}')\\gexec\n\
             SELECT format('CREATE DATABASE %I OWNER %I', '{d}', '{d}') WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = '{d}')\\gexec\n\
             REVOKE ALL ON DATABASE \"{d}\" FROM PUBLIC;\n"
        ));
        if !logins.contains(database.as_str()) {
            sql.push_str(&format!(
                "ALTER ROLE \"{d}\" WITH NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE;\n\
                 COMMENT ON ROLE \"{d}\" IS NULL;\n"
            ));
        }
    }
    for (name, (database, _)) in &found.logins {
        match wanted.logins.iter().find(|l| l.name == *name) {
            None => sql.push_str(&leave(name, database, found, true)),
            Some(l) if l.database != *database => {
                sql.push_str(&leave(name, database, found, false));
            }
            Some(_) => {}
        }
    }
    for login in &wanted.logins {
        let (l, d, p) = (
            quote(&login.name),
            quote(&login.database),
            quote(&login.password),
        );
        sql.push_str(&format!(
            "SELECT format('CREATE ROLE %I LOGIN', '{l}') WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = '{l}')\\gexec\n\
             ALTER ROLE \"{l}\" WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE PASSWORD '{p}';\n\
             COMMENT ON ROLE \"{l}\" IS '{mark}';\n\
             GRANT CONNECT, TEMPORARY ON DATABASE \"{d}\" TO \"{l}\";\n",
            mark = mark(login)
        ));
        if login.name == login.database {
            continue;
        }
        match login.access {
            Access::Full => sql.push_str(&format!(
                "GRANT \"{d}\" TO \"{l}\";\n\
                 ALTER ROLE \"{l}\" IN DATABASE \"{d}\" SET role = '{d}';\n"
            )),
            Access::Read => sql.push_str(&format!(
                "REVOKE \"{d}\" FROM \"{l}\";\n\
                 ALTER ROLE \"{l}\" IN DATABASE \"{d}\" RESET role;\n"
            )),
        }
    }
    let readers: BTreeMap<&str, Vec<&Login>> = wanted
        .logins
        .iter()
        .filter(|l| l.access == Access::Read)
        .fold(BTreeMap::new(), |mut by, l| {
            by.entry(l.database.as_str()).or_default().push(l);
            by
        });
    for (database, readers) in readers {
        let d = quote(database);
        sql.push_str(&format!("\\connect \"{d}\"\n"));
        for reader in readers {
            let l = quote(&reader.name);
            sql.push_str(&format!(
                "DO $innos$ DECLARE s record; BEGIN \
                 FOR s IN SELECT nspname FROM pg_namespace WHERE nspname = 'public' \
                 OR nspowner = (SELECT oid FROM pg_roles WHERE rolname = '{d}') LOOP \
                 EXECUTE format('GRANT USAGE ON SCHEMA %I TO %I', s.nspname, '{l}'); \
                 EXECUTE format('GRANT SELECT ON ALL TABLES IN SCHEMA %I TO %I', s.nspname, '{l}'); \
                 EXECUTE format('GRANT SELECT ON ALL SEQUENCES IN SCHEMA %I TO %I', s.nspname, '{l}'); \
                 END LOOP; END $innos$;\n\
                 ALTER DEFAULT PRIVILEGES FOR ROLE \"{d}\" GRANT SELECT ON TABLES TO \"{l}\";\n\
                 ALTER DEFAULT PRIVILEGES FOR ROLE \"{d}\" GRANT SELECT ON SEQUENCES TO \"{l}\";\n"
            ));
        }
        sql.push_str("\\connect app\n");
    }
    sql
}

fn leave(name: &str, database: &str, found: &Inventory, gone: bool) -> String {
    let (l, d) = (quote(name), quote(database));
    let mut sql = String::new();
    if found.databases.contains(database) {
        if name == database {
            return format!(
                "ALTER ROLE \"{l}\" WITH NOLOGIN;\n\
                 COMMENT ON ROLE \"{l}\" IS NULL;\n"
            );
        }
        sql.push_str(&format!(
            "\\connect \"{d}\"\n\
             REASSIGN OWNED BY \"{l}\" TO \"{d}\";\n\
             DROP OWNED BY \"{l}\";\n\
             \\connect app\n\
             ALTER ROLE \"{l}\" IN DATABASE \"{d}\" RESET ALL;\n\
             REVOKE ALL ON DATABASE \"{d}\" FROM \"{l}\";\n\
             REVOKE \"{d}\" FROM \"{l}\";\n"
        ));
    }
    if !gone {
        return sql;
    }
    sql.push_str(&format!(
        "SELECT format('DROP ROLE %I', '{l}') WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = '{l}')\\gexec\n"
    ));
    sql
}

fn mysql(wanted: &Wanted, found: &Inventory) -> String {
    let mut sql = String::new();
    for database in &wanted.databases {
        sql.push_str(&format!(
            "CREATE DATABASE IF NOT EXISTS `{}`;\n",
            database.replace('`', "")
        ));
    }
    for name in found.logins.keys() {
        if !wanted.logins.iter().any(|l| l.name == *name) {
            sql.push_str(&format!("DROP USER IF EXISTS '{}'@'%';\n", quote(name)));
        }
    }
    for login in &wanted.logins {
        let (l, p) = (quote(&login.name), quote(&login.password));
        let d = login.database.replace('`', "");
        let changed = found
            .logins
            .get(&login.name)
            .is_some_and(|had| *had != (login.database.clone(), login.access));
        sql.push_str(&format!(
            "CREATE USER IF NOT EXISTS '{l}'@'%' IDENTIFIED BY '{p}';\n\
             ALTER USER '{l}'@'%' IDENTIFIED BY '{p}' COMMENT '{mark}';\n",
            mark = mark(login)
        ));
        if changed {
            sql.push_str(&format!(
                "REVOKE ALL PRIVILEGES, GRANT OPTION FROM '{l}'@'%';\n"
            ));
        }
        let privileges = match login.access {
            Access::Full => "ALL PRIVILEGES",
            Access::Read => "SELECT, SHOW VIEW",
        };
        sql.push_str(&format!("GRANT {privileges} ON `{d}`.* TO '{l}'@'%';\n"));
    }
    sql
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(name: &str, database: &str, access: Access) -> Login {
        Login {
            name: name.into(),
            password: format!("{name}passwordpassword").replace('-', ""),
            database: database.into(),
            access,
        }
    }

    #[test]
    fn reads_what_the_server_already_has() {
        let postgres = Database {
            engine: Engine::Postgres,
            version: "18".into(),
        };
        let found = postgres.parse_inventory(
            "login|api|innos login shop full\nlogin|rep|innos login shop read\ndatabase|app|\ndatabase|shop|\ndatabase|old|\n",
        );
        assert_eq!(found.logins["api"], ("shop".into(), Access::Full));
        assert_eq!(found.logins["rep"], ("shop".into(), Access::Read));
        let mysql = Database {
            engine: Engine::Mysql,
            version: "8.4".into(),
        };
        let found = mysql.parse_inventory(
            "login|api|{\"comment\": \"innos login shop full\"}\ndatabase|shop|\ndatabase|sys|\ndatabase|old|\n",
        );
        assert_eq!(found.logins["api"], ("shop".into(), Access::Full));
        let wanted = Wanted {
            databases: BTreeSet::from(["shop".into()]),
            logins: vec![login("api", "shop", Access::Full)],
        };
        assert_eq!(wanted.unused(&found), vec!["old".to_owned()]);
        assert!(wanted.valid());
    }

    #[test]
    fn shares_a_database_with_a_login_for_each_service() {
        let wanted = Wanted {
            databases: BTreeSet::from(["shop".into(), "billing".into()]),
            logins: vec![
                login("api", "shop", Access::Full),
                login("reports", "shop", Access::Read),
                login("billing", "billing", Access::Full),
            ],
        };
        let found = Inventory {
            logins: BTreeMap::from([
                ("gone".into(), ("shop".into(), Access::Full)),
                ("old-owner".into(), ("old-owner".into(), Access::Full)),
            ]),
            databases: BTreeSet::from(["shop".into(), "old-owner".into()]),
        };
        let sql = postgres(&wanted, &found);
        assert!(sql.contains("ALTER ROLE \"shop\" WITH NOLOGIN"));
        assert!(!sql.contains("ALTER ROLE \"billing\" WITH NOLOGIN"));
        assert!(sql.contains("GRANT \"shop\" TO \"api\""));
        assert!(sql.contains("ALTER ROLE \"api\" IN DATABASE \"shop\" SET role = 'shop'"));
        assert!(sql.contains("COMMENT ON ROLE \"reports\" IS 'innos login shop read'"));
        assert!(
            sql.contains("GRANT SELECT ON ALL TABLES IN SCHEMA %I TO %I', s.nspname, 'reports'")
        );
        assert!(sql.contains("REASSIGN OWNED BY \"gone\" TO \"shop\""));
        assert!(sql.contains("ALTER ROLE \"old-owner\" WITH NOLOGIN"));
        assert!(!sql.contains("DROP DATABASE"));

        let sql = mysql(&wanted, &found);
        assert!(sql.contains("GRANT SELECT, SHOW VIEW ON `shop`.* TO 'reports'@'%'"));
        assert!(sql.contains("DROP USER IF EXISTS 'gone'@'%'"));
        assert!(!sql.contains("REVOKE"));
        assert!(!sql.contains("DROP DATABASE"));
    }
}
