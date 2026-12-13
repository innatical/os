use axum::http::StatusCode;
use innos::{
    api::{Boxed, Linked, NewPerson, PersonView, Server},
    auth::ADMIN,
    error::{AppError, Result},
    store::{Store, User},
};

use crate::{node::Hooks, people, store::Hosting as _};

impl Hooks {
    fn store(&self) -> &Store {
        self.remote.store()
    }

    async fn linux_name(&self, user: &User) -> Result<Option<String>> {
        let store = self.store();
        if store.link().await?.is_some_and(|link| link.account_id == user.id) {
            return store.linux_user().await;
        }
        Ok(store.member(&user.id).await?.map(|member| member.linux_user))
    }

    async fn person_for_linux(&self, name: &str) -> Result<Option<User>> {
        let store = self.store();
        if let Some(link) = store.link().await?
            && store.linux_user().await?.as_deref() == Some(name)
        {
            return Ok(Some(people::owner(&link)));
        }
        Ok(store
            .members()
            .await?
            .into_iter()
            .find(|member| member.linux_user == name)
            .and_then(|member| {
                Some(User {
                    id: member.account_id?,
                    username: member.email,
                    role: member.role,
                })
            }))
    }

    async fn is_owner(&self, user: &User) -> Result<bool> {
        let link = self.store().link().await?;
        Ok(link.is_some_and(|link| link.account_id == user.id))
    }

    async fn people(&self, me: &User) -> Result<Vec<PersonView>> {
        let store = self.store();
        let mut people = Vec::new();
        if let Some(link) = store.link().await? {
            people.push(PersonView {
                me: me.id == link.account_id,
                id: link.account_id,
                name: link.account_email,
                role: ADMIN.into(),
                account: store.linux_user().await?,
                owner: true,
                pending: false,
            });
        }
        for member in store.members().await? {
            people.push(PersonView {
                me: member.account_id.as_deref() == Some(me.id.as_str()),
                id: member.email.clone(),
                name: member.email,
                role: member.role,
                account: Some(member.linux_user),
                owner: false,
                pending: member.account_id.is_none(),
            });
        }
        Ok(people)
    }

    async fn person_account(&self, me: &User, id: &str) -> Result<String> {
        let refused = |code| AppError::Api(StatusCode::CONFLICT, code);
        let store = self.store();
        if store.link().await?.is_some_and(|link| link.account_id == id) {
            return Err(refused("owner"));
        }
        let member = store
            .members()
            .await?
            .into_iter()
            .find(|m| m.email.eq_ignore_ascii_case(id))
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_found"))?;
        if member.account_id.as_deref() == Some(me.id.as_str()) {
            return Err(refused("yourself"));
        }
        Ok(member.linux_user)
    }

    async fn remove(&self, id: &str) -> Result<()> {
        match self.remote.uninvite(id).await {
            Ok(()) | Err(AppError::Api(StatusCode::NOT_FOUND, _)) => {}
            Err(error) => return Err(error),
        }
        self.store().remove_member(id).await?;
        Ok(())
    }
}

impl Linked for Hooks {
    fn linux_name<'a>(&'a self, user: &'a User) -> Boxed<'a, Result<Option<String>>> {
        Box::pin(Hooks::linux_name(self, user))
    }

    fn person_for_linux<'a>(&'a self, name: &'a str) -> Boxed<'a, Result<Option<User>>> {
        Box::pin(Hooks::person_for_linux(self, name))
    }

    fn is_owner<'a>(&'a self, user: &'a User) -> Boxed<'a, Result<bool>> {
        Box::pin(Hooks::is_owner(self, user))
    }

    fn set_owner_account<'a>(&'a self, name: &'a str) -> Boxed<'a, Result<()>> {
        Box::pin(self.store().set_linux_user(name))
    }

    fn people<'a>(&'a self, me: &'a User) -> Boxed<'a, Result<Vec<PersonView>>> {
        Box::pin(Hooks::people(self, me))
    }

    fn invite<'a>(&'a self, server: &'a Server, person: NewPerson) -> Boxed<'a, Result<StatusCode>> {
        Box::pin(crate::api::invite_person(server, &self.remote, person))
    }

    fn person_account<'a>(&'a self, me: &'a User, id: &'a str) -> Boxed<'a, Result<String>> {
        Box::pin(Hooks::person_account(self, me, id))
    }

    fn set_role<'a>(&'a self, id: &'a str, role: &'a str) -> Boxed<'a, Result<bool>> {
        Box::pin(self.store().set_member_role(id, role))
    }

    fn remove<'a>(&'a self, id: &'a str) -> Boxed<'a, Result<()>> {
        Box::pin(Hooks::remove(self, id))
    }
}
