use std::marker::PhantomData;

use axum::{
    extract::{FromRequestParts, RawPathParams},
    http::request::Parts,
};
use innos::{
    api::{caller, refused},
    auth::LIMITED,
    error::{AppError, Result},
    roles::{Caller, Needs, Permission, Reach},
};
use serde_json::{Value, json};

use crate::{
    deploy::Spec,
    node::{Hosted, Node},
};

/// Someone with the permission for the service, database or job in the path.
pub struct On<N>(pub Caller, pub PhantomData<N>);

/// Someone with the permission for at least one project. What they get has to be narrowed down to those.
pub struct Somewhere<N>(pub Caller, pub PhantomData<N>);

impl<N: Needs> FromRequestParts<Node> for On<N> {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &Node) -> Result<Self> {
        let who = caller(parts, &state.core).await?;
        if !who.may(N::PERMISSION) {
            if !who.reach.may_somewhere(N::PERMISSION) {
                return Err(refused(&who, N::PERMISSION));
            }
            let params = RawPathParams::from_request_parts(parts, state)
                .await
                .map_err(AppError::internal)?;
            let named = ["service", "job", "name"]
                .iter()
                .find_map(|key| params.iter().find(|(found, _)| found == key))
                .map(|(_, name)| name.to_owned())
                .ok_or_else(|| refused(&who, N::PERMISSION))?;
            require(state, &who, N::PERMISSION, &named).await?;
        }
        Ok(Self(who, PhantomData))
    }
}

impl<N: Needs> FromRequestParts<Node> for Somewhere<N> {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &Node) -> Result<Self> {
        let who = caller(parts, &state.core).await?;
        match who.reach.may_somewhere(N::PERMISSION) {
            true => Ok(Self(who, PhantomData)),
            false => Err(refused(&who, N::PERMISSION)),
        }
    }
}

pub async fn spec(state: &Hosted) -> Spec {
    state.cluster.deploy_reading().await.or_default()
}

pub async fn require(
    state: &Hosted,
    who: &Caller,
    permission: Permission,
    service: &str,
) -> Result<()> {
    if who.may(permission) {
        return Ok(());
    }
    let spec = spec(state).await;
    match who.reach.may_in(permission, spec.project_of(service)) {
        true => Ok(()),
        false => Err(refused(who, permission)),
    }
}

/// Which services someone may know about.
pub enum Sees {
    Everything,
    Some(Box<Spec>, Reach),
}

impl Sees {
    pub async fn of(state: &Hosted, who: &Caller) -> Self {
        if who.may(Permission::See) {
            return Self::Everything;
        }
        Self::Some(Box::new(spec(state).await), who.reach.clone())
    }

    /// Like `of`, but standard accounts know about everything that runs on their machine.
    pub async fn on_machine(state: &Hosted, who: &Caller) -> Self {
        match who.user.role == LIMITED {
            true => Self::of(state, who).await,
            false => Self::Everything,
        }
    }

    pub fn service(&self, name: &str) -> bool {
        match self {
            Self::Everything => true,
            Self::Some(spec, reach) => reach.may_in(Permission::See, spec.project_of(name)),
        }
    }

    pub fn project(&self, name: &str) -> bool {
        match self {
            Self::Everything => true,
            Self::Some(_, reach) => reach.may_in(Permission::See, Some(name)),
        }
    }

    /// The services a sentence is about.
    fn named_in<'a>(&self, text: &'a str) -> Vec<&'a str> {
        let Self::Some(spec, _) = self else {
            return Vec::new();
        };
        text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .filter(|word| spec.services.contains_key(*word))
            .collect()
    }

    fn all(&self) -> bool {
        matches!(self, Self::Everything)
    }

    fn list(&self, list: &mut Value, key: &str) {
        if let Some(list) = list.as_array_mut() {
            list.retain(|entry| entry[key].as_str().is_some_and(|name| self.service(name)));
        }
    }

    fn map(&self, map: &Value) -> Value {
        let kept = map
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(name, _)| self.service(name))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        Value::Object(kept)
    }

    pub fn plan(&self, mut plan: Value) -> Value {
        if !self.all() {
            self.list(&mut plan["steps"], "service");
            self.list(&mut plan["notes"], "service");
        }
        plan
    }

    pub fn jobs(&self, mut jobs: Value) -> Value {
        if !self.all() {
            self.list(&mut jobs["jobs"], "name");
        }
        jobs
    }

    /// Leaves out everything about other projects and the cluster itself.
    pub fn deployment(&self, mut view: Value) -> Value {
        if self.all() {
            return view;
        }
        let mut items = view["items"].take();
        self.list(&mut items, "name");
        let mut domains = view["traffic"]["domains"].take();
        self.list(&mut domains, "service");
        let mut public = view["traffic"]["public"].take();
        self.list(&mut public, "service");
        let mut vaults = view["vaults"]["services"].take();
        self.list(&mut vaults, "service");
        let mut own = view["vaults"]["projects"].take();
        if let Some(own) = own.as_array_mut() {
            own.retain(|vault| vault["project"].as_str().is_some_and(|name| self.project(name)));
        }
        let mut history = view["history"].take();
        if let Some(history) = history.as_array_mut() {
            history.retain(|release| {
                release["project"].as_str().is_some_and(|name| self.project(name))
            });
            for release in history {
                if let Some(changes) = release["changes"].as_array_mut() {
                    changes.retain(|change| {
                        let names = self.named_in(change.as_str().unwrap_or_default());
                        !names.is_empty() && names.iter().all(|name| self.service(name))
                    });
                }
                let error = release["error"].as_str().unwrap_or_default();
                if !self.named_in(error).iter().all(|name| self.service(name)) {
                    release["error"] = json!("It didn't finish.");
                }
            }
        }
        let projects: serde_json::Map<String, Value> = view["projects"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(name, _)| self.project(name))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        let activity = &view["activity"];
        let activity = json!({
            "rolling": self.map(&activity["rolling"]),
            "failures": self.map(&activity["failures"]),
            "scaled": self.map(&activity["scaled"]),
            "databases": self.map(&activity["databases"]),
            "checked_at": activity["checked_at"],
        });
        json!({
            "source": null,
            "file": null,
            "projects": projects,
            "items": items,
            "plan": self.plan(view["plan"].take()),
            "activity": activity,
            "key": null,
            "history": history,
            "waiting": null,
            "held": view["held"],
            "approve": view["approve"],
            "vaults": {
                "locked": view["vaults"]["locked"],
                "shared": [],
                "services": vaults,
                "projects": own,
            },
            "traffic": { "entries": [], "domains": domains, "public": public, "tunnel": null },
            "logs": view["logs"],
            "autoscale": null,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{merge, parse_toml};

    fn shop() -> Sees {
        let file = |name: &str| format!("[services.{name}]\nimage = 'x'\n");
        let projects = [("shop", "web"), ("blog", "posts")]
            .map(|(project, service)| (project.to_owned(), file(service)))
            .into();
        let spec = parse_toml(&merge(&file("proxy"), &projects).unwrap()).unwrap();
        Sees::Some(Box::new(spec), Reach::of([Permission::See], Some("shop")))
    }

    #[test]
    fn someone_in_one_project_only_sees_that_one() {
        let sees = shop();
        assert!(sees.service("web"));
        for other in ["posts", "proxy", "nothing"] {
            assert!(!sees.service(other), "{other}");
        }
        let seen = sees.deployment(json!({
            "source": { "kind": "git", "url": "hidden" },
            "file": "hidden",
            "projects": { "shop": { "file": "mine" }, "blog": { "file": "hidden" } },
            "items": [{ "name": "web" }, { "name": "posts", "from": "hidden" }],
            "plan": {
                "steps": [{ "service": "proxy", "text": "hidden" }],
                "notes": [{ "service": "web", "text": "mine" }],
            },
            "activity": {
                "failures": { "posts": "hidden", "web": "mine" },
                "git": { "error": "hidden" },
                "issuing": { "blog.example.com": "hidden" },
            },
            "key": "hidden",
            "history": [
                { "project": null, "title": "hidden" },
                { "project": "blog", "title": "hidden" },
                {
                    "project": "shop",
                    "title": "mine",
                    "changes": ["Install web on one", "Install proxy, hidden"],
                    "error": "posts couldn't start: hidden",
                },
            ],
            "waiting": { "title": "hidden" },
            "held": false,
            "approve": true,
            "vaults": {
                "locked": false,
                "shared": [{ "name": "hidden" }],
                "services": [{ "service": "posts", "own": "hidden" }, { "service": "web" }],
                "projects": [{ "project": "blog", "own": "hidden" }, { "project": "shop" }],
            },
            "traffic": {
                "entries": [{ "address": "hidden" }],
                "domains": [{ "domain": "hidden", "service": "posts" }, { "service": "web" }],
                "tunnel": { "by": "hidden" },
            },
            "autoscale": { "cloud": "hidden" },
        }));
        assert!(!seen.to_string().contains("hidden"), "{seen}");
        assert_eq!(seen["items"], json!([{ "name": "web" }]));
        assert_eq!(seen["activity"]["failures"], json!({ "web": "mine" }));
        assert_eq!(seen["history"][0]["title"], "mine");
        assert_eq!(seen["history"][0]["changes"], json!(["Install web on one"]));
        assert_eq!(seen["projects"]["shop"]["file"], "mine");
        assert_eq!(seen["plan"]["notes"][0]["text"], "mine");
    }
}
