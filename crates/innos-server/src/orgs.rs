use std::collections::{BTreeMap, BTreeSet};

use innos::{
    accounts::Accounts,
    auth::{ADMIN, STANDARD},
    error::Result,
    store::{Mode, Store, User},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    people,
    roles::{self, Grant},
    store::Hosting as _,
    visits::Visitor,
};

/// What innaticalCloud says about the organization this server belongs to.
#[derive(Debug, Deserialize)]
pub struct Organization {
    name: String,
    roles: Vec<Role>,
    people: Vec<Person>,
}

#[derive(Debug, Deserialize)]
struct Role {
    id: Uuid,
    name: String,
    #[serde(default)]
    everyone: bool,
}

#[derive(Debug, Deserialize)]
struct Person {
    id: Uuid,
    access: String,
    #[serde(default)]
    roles: Vec<Uuid>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Known {
    pub name: String,
    pub roles: Vec<KnownRole>,
    /// The organization roles people have, by the name they're listed with, in lowercase.
    pub people: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct KnownRole {
    pub id: String,
    pub name: String,
    pub everyone: bool,
    pub grants: Vec<Grant>,
}

const SUBJECT: &str = "org:";

/// How an organization role is named in the grants.
pub fn subject(role: &str) -> String {
    format!("{SUBJECT}{role}")
}

pub fn is_subject(subject: &str) -> bool {
    subject.starts_with(SUBJECT)
}

fn joined(roles: &[Uuid]) -> String {
    let roles: BTreeSet<String> = roles.iter().map(Uuid::to_string).collect();
    roles.into_iter().collect::<Vec<_>>().join(",")
}

fn split(roles: &str) -> impl Iterator<Item = &str> {
    roles.split(',').filter(|role| !role.is_empty())
}

async fn learn(store: &Store, account: &str, roles: &[Uuid]) -> Result<bool> {
    let roles = joined(roles);
    let known: Option<String> =
        sqlx::query_scalar("SELECT roles FROM org_people WHERE account_id = $1")
            .bind(account)
            .fetch_optional(&store.pool())
            .await?;
    if known.unwrap_or_default() == roles {
        return Ok(false);
    }
    if roles.is_empty() {
        sqlx::query("DELETE FROM org_people WHERE account_id = $1")
            .bind(account)
            .execute(&store.pool())
            .await?;
    } else {
        sqlx::query(
            "INSERT INTO org_people (account_id, roles) VALUES ($1, $2)
             ON CONFLICT (account_id) DO UPDATE SET roles = excluded.roles",
        )
        .bind(account)
        .bind(&roles)
        .execute(&store.pool())
        .await?;
    }
    store.touched("org_people", "account_id", account);
    Ok(true)
}

/// Keeps the organization roles someone signed in with.
pub async fn signed_in(store: &Store, visitor: &Visitor) -> Result<()> {
    let roles = match (&visitor.access, &visitor.roles) {
        (None, _) => &[][..],
        (Some(_), Some(roles)) => roles,
        (Some(_), None) => return Ok(()),
    };
    learn(store, &visitor.account_id, roles).await.map(drop)
}

/// The organization roles of someone, who is known here by account, local id or email.
pub async fn held(store: &Store, user: &User) -> Result<Vec<String>> {
    let held: Option<String> = sqlx::query_scalar(
        "SELECT roles FROM org_people
         WHERE account_id = $1
            OR account_id = (SELECT cloud_id FROM users WHERE id = $1)
            OR account_id = (SELECT account_id FROM members WHERE email = $1 COLLATE NOCASE)",
    )
    .bind(&user.id)
    .fetch_optional(&store.pool())
    .await?;
    Ok(held.iter().flat_map(|roles| split(roles)).map(str::to_owned).collect())
}

pub async fn role_name(store: &Store, id: &str) -> Result<Option<String>> {
    Ok(sqlx::query_scalar("SELECT name FROM org_roles WHERE id = $1")
        .bind(id)
        .fetch_optional(&store.pool())
        .await?)
}

async fn role_ids(store: &Store) -> Result<BTreeSet<String>> {
    let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM org_roles")
        .fetch_all(&store.pool())
        .await?;
    Ok(ids.into_iter().collect())
}

pub async fn known(store: &Store) -> Result<Option<Known>> {
    let rows: Vec<(String, String, String, bool)> = sqlx::query_as(
        "SELECT id, organization, name, everyone FROM org_roles ORDER BY everyone, lower(name)",
    )
    .fetch_all(&store.pool())
    .await?;
    let Some(name) = rows.first().map(|(_, organization, ..)| organization.clone()) else {
        return Ok(None);
    };
    let mut given = roles::grants(store).await?;
    let roles: Vec<KnownRole> = rows
        .into_iter()
        .map(|(id, _, name, everyone)| KnownRole {
            grants: given.remove(&subject(&id)).unwrap_or_default(),
            id,
            name,
            everyone,
        })
        .collect();
    let holders: Vec<(String, String)> = sqlx::query_as(
        "SELECT lower(p.email), o.roles FROM org_people o
         JOIN members p ON p.account_id = o.account_id
         UNION
         SELECT lower(u.username), o.roles FROM org_people o
         JOIN users u ON u.cloud_id = o.account_id",
    )
    .fetch_all(&store.pool())
    .await?;
    let people = holders
        .into_iter()
        .map(|(name, roles)| (name, split(&roles).map(str::to_owned).collect()))
        .collect();
    Ok(Some(Known {
        name,
        roles,
        people,
    }))
}

async fn keep_roles(store: &Store, organization: &str, roles: &[Role]) -> Result<bool> {
    let wanted: BTreeSet<(String, String, String, bool)> = roles
        .iter()
        .map(|role| {
            let id = role.id.to_string();
            (id, organization.to_owned(), role.name.clone(), role.everyone)
        })
        .collect();
    let have: Vec<(String, String, String, bool)> =
        sqlx::query_as("SELECT id, organization, name, everyone FROM org_roles")
            .fetch_all(&store.pool())
            .await?;
    let have: BTreeSet<_> = have.into_iter().collect();
    let given = roles::grants(store).await?;
    let lost: Vec<&String> = given
        .keys()
        .filter(|given| is_subject(given))
        .filter(|given| !wanted.iter().any(|(id, ..)| subject(id) == **given))
        .collect();
    for subject in &lost {
        roles::set_grants(store, subject, &[]).await?;
    }
    if have == wanted {
        return Ok(!lost.is_empty());
    }
    let mut tx = store.pool().begin().await?;
    sqlx::query("DELETE FROM org_roles").execute(&mut *tx).await?;
    for (id, organization, name, everyone) in &wanted {
        sqlx::query(
            "INSERT INTO org_roles (id, organization, name, everyone) VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(organization)
        .bind(name)
        .bind(everyone)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    store.touched_all("org_roles");
    Ok(true)
}

/// Ends what someone who left the organization still had open.
async fn sign_out(store: &Store, account: &str) -> Result<()> {
    for (table, column, sql) in [
        ("visits", "account_id", "DELETE FROM visits WHERE account_id = $1"),
        ("file_passwords", "user_id", "DELETE FROM file_passwords WHERE user_id = $1"),
    ] {
        let done = sqlx::query(sql).bind(account).execute(&store.pool()).await?;
        if done.rows_affected() > 0 {
            store.touched(table, column, account);
        }
    }
    Ok(())
}

/// Brings roles and people in line with the organization, or lets go of them when there's none.
pub async fn follow(
    store: &Store,
    accounts: &Accounts,
    organization: Option<&Organization>,
) -> Result<bool> {
    let (name, roles, people) = match organization {
        Some(known) => (known.name.as_str(), &known.roles[..], &known.people[..]),
        None => ("", &[][..], &[][..]),
    };
    let mut changed = keep_roles(store, name, roles).await?;
    let people: BTreeMap<String, &Person> =
        people.iter().map(|person| (person.id.to_string(), person)).collect();
    let here: Vec<String> = sqlx::query_scalar(
        "SELECT account_id FROM org_people
         UNION SELECT account_id FROM members WHERE account_id IS NOT NULL
         UNION SELECT cloud_id FROM users WHERE cloud_id IS NOT NULL",
    )
    .fetch_all(&store.pool())
    .await?;
    for account in here {
        let roles = people.get(&account).map_or(&[][..], |person| &person.roles);
        changed |= learn(store, &account, roles).await?;
    }
    let local = store.mode().await? == Mode::Local;
    for member in store.members().await? {
        let Some(account) = member.account_id.as_deref().filter(|_| member.via_org) else {
            continue;
        };
        let access = match people.get(account) {
            Some(person) if [ADMIN, STANDARD].contains(&person.access.as_str()) => &person.access,
            Some(_) => continue,
            None => {
                sign_out(store, account).await?;
                STANDARD
            }
        };
        if !local {
            changed |= people::follow_access(store, accounts, &member, access).await?;
        }
    }
    Ok(changed)
}

/// Whether someone who isn't an admin just signed in with a role this server hasn't heard of.
pub async fn unheard(store: &Store, visitor: &Visitor) -> Result<bool> {
    let standard = visitor.access.as_deref() == Some(STANDARD);
    let Some(roles) = visitor.roles.as_ref().filter(|_| standard) else {
        return Ok(false);
    };
    let known = role_ids(store).await?;
    Ok(roles.iter().any(|role| !known.contains(&role.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use innos::{
        auth::LIMITED,
        roles::Permission::{Deploy, Logs},
    };

    const BACKEND: Uuid = Uuid::from_u128(1);
    const EVERYONE: Uuid = Uuid::from_u128(2);
    const GRACE: Uuid = Uuid::from_u128(10);
    const LIN: Uuid = Uuid::from_u128(11);

    struct Bed {
        store: Store,
        accounts: Accounts,
        dir: std::path::PathBuf,
    }

    async fn bed() -> Bed {
        let dir = std::env::temp_dir().join(format!("innos-orgs-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("etc")).unwrap();
        std::fs::write(dir.join("etc/passwd"), "").unwrap();
        Bed {
            store: crate::store::open(&dir.join("innos.db")).await.unwrap(),
            accounts: Accounts::at(dir.join("etc"), dir.join("bin")),
            dir,
        }
    }

    fn acme(people: &[(Uuid, &str, &[Uuid])]) -> Organization {
        let role = |id, name: &str, everyone| Role {
            id,
            name: name.into(),
            everyone,
        };
        Organization {
            name: "Acme".into(),
            roles: vec![role(BACKEND, "Backend", false), role(EVERYONE, "Everyone", true)],
            people: people
                .iter()
                .map(|(id, access, roles)| Person {
                    id: *id,
                    access: (*access).into(),
                    roles: roles.to_vec(),
                })
                .collect(),
        }
    }

    fn grant(role: &str, project: Option<&str>) -> Grant {
        Grant {
            role: role.into(),
            project: project.map(str::to_owned),
        }
    }

    fn visitor(id: Uuid, access: Option<&str>, roles: Option<&[Uuid]>) -> Visitor {
        Visitor {
            account_id: id.to_string(),
            email: None,
            username: None,
            auth_at: None,
            access: access.map(str::to_owned),
            roles: roles.map(<[Uuid]>::to_vec),
            purpose: None,
        }
    }

    fn known_as(id: &str) -> User {
        User {
            id: id.into(),
            username: "grace@example.com".into(),
            role: LIMITED.into(),
        }
    }

    #[tokio::test]
    async fn people_have_what_their_organization_roles_were_given() {
        let Bed { store, accounts, dir } = bed().await;
        let grace = GRACE.to_string();
        store.add_org_member("grace@example.com", STANDARD, "grace", &grace).await.unwrap();
        let org = acme(&[(GRACE, STANDARD, &[BACKEND, EVERYONE])]);
        assert!(follow(&store, &accounts, Some(&org)).await.unwrap());
        assert!(!follow(&store, &accounts, Some(&org)).await.unwrap(), "nothing was new");

        let backend = subject(&BACKEND.to_string());
        roles::set_grants(&store, &backend, &[grant("developer", Some("shop"))]).await.unwrap();
        let everyone = subject(&EVERYONE.to_string());
        roles::set_grants(&store, &everyone, &[grant("viewer", None)]).await.unwrap();
        for id in [grace.as_str(), "Grace@example.com"] {
            let reach = roles::reach(&store, &known_as(id)).await.unwrap();
            assert!(reach.may_in(Deploy, Some("shop")), "{id}");
            assert!(reach.may(Logs) && !reach.may(Deploy), "{id}");
        }
        let seen = known(&store).await.unwrap().unwrap();
        assert_eq!(seen.name, "Acme");
        assert_eq!(seen.roles[0].grants, [grant("developer", Some("shop"))]);
        assert_eq!(seen.people["grace@example.com"].len(), 2);

        signed_in(&store, &visitor(GRACE, Some(STANDARD), None)).await.unwrap();
        assert_eq!(held(&store, &known_as(&grace)).await.unwrap().len(), 2, "an older Cloud");
        signed_in(&store, &visitor(GRACE, Some(STANDARD), Some(&[EVERYONE]))).await.unwrap();
        let reach = roles::reach(&store, &known_as(&grace)).await.unwrap();
        assert!(reach.may(Logs) && !reach.may_in(Deploy, Some("shop")));
        signed_in(&store, &visitor(GRACE, None, None)).await.unwrap();
        assert!(held(&store, &known_as(&grace)).await.unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn leaving_the_organization_takes_everything_back() {
        let Bed { store, accounts, dir } = bed().await;
        let (grace, lin) = (GRACE.to_string(), LIN.to_string());
        store.add_org_member("grace@example.com", ADMIN, "grace", &grace).await.unwrap();
        store.add_member("lin@example.com", STANDARD, "lin").await.unwrap();
        store.claim_member("lin@example.com", &lin).await.unwrap();
        let both = acme(&[(GRACE, ADMIN, &[BACKEND]), (LIN, STANDARD, &[BACKEND])]);
        follow(&store, &accounts, Some(&both)).await.unwrap();
        let hour = std::time::Duration::from_secs(3600);
        for (token, account) in [(b"1", &grace), (b"2", &lin)] {
            store.save_visit(token, "host", hour, account, None).await.unwrap();
        }

        assert!(follow(&store, &accounts, Some(&acme(&[]))).await.unwrap());
        assert!(store.visit(b"1", "host").await.unwrap().is_none());
        assert!(store.visit(b"2", "host").await.unwrap().is_some(), "lin was invited by hand");
        for id in [&grace, &lin] {
            assert!(held(&store, &known_as(id)).await.unwrap().is_empty());
        }
        assert_eq!(store.member(&grace).await.unwrap().unwrap().role, STANDARD);

        let backend = subject(&BACKEND.to_string());
        roles::set_grants(&store, &backend, &[grant("viewer", None)]).await.unwrap();
        roles::set_grants(&store, "lin@example.com", &[grant("viewer", None)]).await.unwrap();
        follow(&store, &accounts, None).await.unwrap();
        assert_eq!(known(&store).await.unwrap(), None);
        let left = roles::grants(&store).await.unwrap();
        assert_eq!(left.keys().collect::<Vec<_>>(), ["lin@example.com"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn limited_people_stay_limited() {
        let Bed { store, accounts, dir } = bed().await;
        let grace = GRACE.to_string();
        store.add_org_member("grace@example.com", LIMITED, "grace", &grace).await.unwrap();
        let role = async || store.member(&grace).await.unwrap().unwrap().role;
        let standard = acme(&[(GRACE, STANDARD, &[])]);
        follow(&store, &accounts, Some(&standard)).await.unwrap();
        assert_eq!(role().await, LIMITED);
        let admin = acme(&[(GRACE, ADMIN, &[])]);
        follow(&store, &accounts, Some(&admin)).await.unwrap();
        assert_eq!(role().await, ADMIN);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
