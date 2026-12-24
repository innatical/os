use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{auth, store::User};

pub trait Needs: Send + Sync + 'static {
    const PERMISSION: Permission;
}

macro_rules! permissions {
    ($($name:ident $word:literal $per_project:literal,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum Permission {
            $($name,)*
        }

        impl Permission {
            pub const ALL: &'static [Self] = &[$(Self::$name,)*];

            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$name => $word,)*
                }
            }

            pub fn per_project(self) -> bool {
                match self {
                    $(Self::$name => $per_project,)*
                }
            }
        }

        pub mod needs {
            $(
                pub struct $name;

                impl super::Needs for $name {
                    const PERMISSION: super::Permission = super::Permission::$name;
                }
            )*
        }
    };
}

permissions! {
    See "see" true,
    Logs "logs" true,
    Deploy "deploy" true,
    Operate "operate" true,
    Secrets "secrets" true,
    Reveal "reveal" true,
    Query "query" true,
    Backups "backups" true,
    Restore "restore" true,
    Exec "exec" true,
    Traffic "traffic" false,
    Servers "servers" false,
    People "people" false,
    Audit "audit" false,
}

impl Permission {
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|p| p.name() == name)
    }
}

/// What someone may do, for the whole cluster and for single projects.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Reach {
    pub everywhere: BTreeSet<Permission>,
    pub projects: BTreeMap<String, BTreeSet<Permission>>,
}

impl Reach {
    pub fn full() -> Self {
        Self {
            everywhere: Permission::ALL.iter().copied().collect(),
            projects: BTreeMap::new(),
        }
    }

    pub fn of(permissions: impl IntoIterator<Item = Permission>, project: Option<&str>) -> Self {
        let mut reach = Self::default();
        reach.add(permissions, project);
        reach
    }

    pub fn add(&mut self, permissions: impl IntoIterator<Item = Permission>, project: Option<&str>) {
        match project {
            None => self.everywhere.extend(permissions),
            Some(project) => self
                .projects
                .entry(project.to_owned())
                .or_default()
                .extend(permissions.into_iter().filter(|p| p.per_project())),
        }
    }

    pub fn may(&self, permission: Permission) -> bool {
        self.everywhere.contains(&permission)
    }

    /// Whether they may do it to something in `project`, or to something outside every project when there's none.
    pub fn may_in(&self, permission: Permission, project: Option<&str>) -> bool {
        self.may(permission)
            || project
                .and_then(|project| self.projects.get(project))
                .is_some_and(|given| given.contains(&permission))
    }

    pub fn may_somewhere(&self, permission: Permission) -> bool {
        self.may(permission) || self.projects.values().any(|given| given.contains(&permission))
    }

    pub fn covers(&self, other: &Self) -> bool {
        other.everywhere.is_subset(&self.everywhere)
            && other
                .projects
                .iter()
                .all(|(project, given)| given.iter().all(|p| self.may_in(*p, Some(project))))
    }
}

/// Whoever sent a request, a person or a token, with what they may do.
#[derive(Clone, Debug)]
pub struct Caller {
    pub user: User,
    pub reach: Reach,
    /// How they're named in the history of deploys.
    pub by: String,
}

impl Caller {
    pub fn is_admin(&self) -> bool {
        self.user.role == auth::ADMIN
    }

    pub fn may(&self, permission: Permission) -> bool {
        self.reach.may(permission)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_what_is_saved() {
        for permission in Permission::ALL {
            assert_eq!(
                serde_json::to_value(permission).unwrap(),
                serde_json::json!(permission.name())
            );
            assert_eq!(Permission::named(permission.name()), Some(*permission));
        }
        assert_eq!(Permission::named("root"), None);
    }

    #[test]
    fn a_project_grant_stays_in_its_project() {
        let reach = Reach::of([Permission::See, Permission::Deploy, Permission::Servers], Some("shop"));
        assert!(reach.may_in(Permission::Deploy, Some("shop")));
        assert!(!reach.may_in(Permission::Deploy, Some("blog")));
        assert!(!reach.may_in(Permission::Deploy, None));
        assert!(!reach.may(Permission::Deploy));
        assert!(reach.may_somewhere(Permission::Deploy));
        assert!(!reach.may_somewhere(Permission::Servers));
    }

    #[test]
    fn nobody_covers_more_than_they_have() {
        let everywhere = Reach::of([Permission::See, Permission::Deploy], None);
        let shop = Reach::of([Permission::See, Permission::Deploy], Some("shop"));
        assert!(everywhere.covers(&shop));
        assert!(!shop.covers(&everywhere));
        assert!(!shop.covers(&Reach::of([Permission::See], Some("blog"))));
        assert!(!everywhere.covers(&Reach::of([Permission::Exec], Some("shop"))));
        assert!(Reach::full().covers(&everywhere));
    }
}
