use std::sync::Arc;

use chrono::Utc;
use tracing::info;
use uuid::Uuid;

use super::{Sandboxes, Setup};
use crate::domain::{Admin, Handle, Role, User, UserId, UserStatus};
use crate::ports::{Identity, IdentityProvider, KeyRepo, UserRepo};
use crate::{Error, Result};

#[derive(Clone)]
pub struct Accounts {
    users: Arc<dyn UserRepo>,
    keys: Arc<dyn KeyRepo>,
    sandboxes: Sandboxes,
    setup: Setup,
    providers: Vec<Arc<dyn IdentityProvider>>,
}

impl Accounts {
    #[must_use]
    pub fn new(
        users: Arc<dyn UserRepo>,
        keys: Arc<dyn KeyRepo>,
        sandboxes: Sandboxes,
        setup: Setup,
        providers: Vec<Arc<dyn IdentityProvider>>,
    ) -> Self {
        Self {
            users,
            keys,
            sandboxes,
            setup,
            providers,
        }
    }

    pub async fn login(&self, provider: &str, identity: Identity) -> Result<User> {
        let subject = User::subject_of(provider, &identity.subject);
        let existing = self.users.by_subject(&subject).await?;
        let Some(role) = identity.role else {
            if let Some(user) = existing.filter(|user| user.status == UserStatus::Active) {
                self.users
                    .update(&User {
                        status: UserStatus::Disabled,
                        ..user.clone()
                    })
                    .await?;
                let user = &user.handle;
                info!(%user, %provider, "disabled a user who lost their role");
            }
            return Err(Error::Forbidden);
        };
        match existing {
            Some(user) if user.status != UserStatus::Active => Err(inactive(&user)),
            Some(user) => {
                let user = User {
                    email: identity.email,
                    picture: identity.picture,
                    role,
                    ..user
                };
                self.users.update(&user).await?;
                Ok(user)
            }
            None => self.register(subject, identity, role).await,
        }
    }

    pub async fn require_active(&self, id: UserId) -> Result<User> {
        match self.users.get(id).await? {
            Some(user) if user.status == UserStatus::Active => Ok(user),
            Some(user) => Err(inactive(&user)),
            None => Err(Error::Inactive("this account was deleted".to_owned())),
        }
    }

    /// `Conflict` for a user being deleted: only finishing the deletion moves them on.
    pub async fn set_enabled(&self, admin: &Admin, target: UserId, enabled: bool) -> Result<User> {
        let user = self.get(target).await?;
        if user.status == UserStatus::Deleting {
            return Err(Error::Conflict(format!(
                "user {} is being deleted",
                user.handle
            )));
        }
        let status = if enabled {
            UserStatus::Active
        } else {
            UserStatus::Disabled
        };
        let user = User { status, ..user };
        self.users.update(&user).await?;
        let (admin, handle) = (admin.handle(), &user.handle);
        if enabled {
            info!(%admin, user = %handle, "enabled a user");
        } else {
            info!(%admin, user = %handle, "disabled a user");
        }
        Ok(user)
    }

    pub async fn list(&self, _: &Admin) -> Result<Vec<User>> {
        self.users.list().await
    }

    /// Deletes the user the provider's subject logged in as, if any, else only has the provider
    /// forget the subject. Whether there was such a user.
    pub async fn delete_identity(
        &self,
        admin: &Admin,
        provider: &str,
        subject: &str,
    ) -> Result<bool> {
        let subject_of_user = User::subject_of(provider, subject);
        if let Some(user) = self.users.by_subject(&subject_of_user).await? {
            self.erase(user, admin.handle()).await?;
            return Ok(true);
        }
        if let Some(provider) = self.provider(provider) {
            provider.forget(subject).await?;
        }
        Ok(false)
    }

    pub async fn delete_user(&self, admin: &Admin, id: UserId) -> Result<()> {
        self.erase(self.get(id).await?, admin.handle()).await
    }

    /// A user deletes themselves, or finishes a deletion of theirs that failed part way, but
    /// never while disabled.
    pub async fn delete_self(&self, id: UserId) -> Result<()> {
        let user = self.users.get(id).await?.ok_or(Error::Forbidden)?;
        if user.status == UserStatus::Disabled {
            return Err(Error::Forbidden);
        }
        let handle = user.handle.clone();
        self.erase(user, &handle).await
    }

    /// Deletes the user and everything they own, each step safe to repeat, so running it again
    /// after a failure finishes the job. The user is marked deleting first, so logins, sessions
    /// and SSH stop at once, and their row goes last, so a retry still finds them.
    async fn erase(&self, user: User, by: &Handle) -> Result<()> {
        if user.status != UserStatus::Deleting {
            self.users
                .update(&User {
                    status: UserStatus::Deleting,
                    ..user.clone()
                })
                .await?;
        }
        self.sandboxes.delete_all(user.id).await?;
        for key in self.keys.list(user.id).await? {
            self.keys.delete(user.id, key.id).await?;
        }
        self.setup.remove_all(user.id).await?;
        if let Some((provider, subject)) = user.subject.split_once(':')
            && let Some(provider) = self.provider(provider)
        {
            provider.forget(subject).await?;
        }
        self.users.delete(user.id).await?;
        info!(user = %user.handle, %by, "deleted a user");
        Ok(())
    }

    async fn get(&self, id: UserId) -> Result<User> {
        self.users
            .get(id)
            .await?
            .ok_or_else(|| Error::NotFound(format!("user {}", id.0)))
    }

    fn provider(&self, id: &str) -> Option<&dyn IdentityProvider> {
        self.providers
            .iter()
            .find(|provider| provider.id() == id)
            .map(AsRef::as_ref)
    }

    async fn register(&self, subject: String, identity: Identity, role: Role) -> Result<User> {
        let base = Handle::from_preferred_username(&identity.username);
        let mut handle = base.clone();
        let mut suffix = 1;
        while self.users.by_handle(&handle).await?.is_some() {
            suffix += 1;
            handle = base.with_suffix(suffix);
        }
        let user = User {
            id: UserId(Uuid::new_v4()),
            subject,
            handle,
            email: identity.email,
            picture: identity.picture,
            role,
            status: UserStatus::Active,
            created_at: Utc::now(),
            hostname_templates: None,
        };
        self.users.insert(&user).await?;
        info!(user = %user.handle, role = ?user.role, "added a user at their first sign-in");
        Ok(user)
    }
}

pub(super) fn inactive(user: &User) -> Error {
    let state = if user.status == UserStatus::Deleting {
        "being deleted"
    } else {
        "disabled"
    };
    Error::Inactive(format!("this account is {state}"))
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use crate::Error;
    use crate::app::Arrival;
    use crate::domain::{PictureUrl, Role, User, UserId, UserStatus};
    use crate::fakes::{
        ADAM_KEY, EVE_KEY, Logs, PROVIDER, World, admin_proof, bytes, file, identity, sandbox_name,
        variable,
    };
    use crate::ports::{Identity, SandboxEngine, UserRepo};

    #[tokio::test]
    async fn people_changes_and_ssh_keys_are_logged_with_who_made_them() {
        let w = World::new();
        let root = w.admin("root").await;
        let admin = admin_proof(&root);
        let adam = w.member("adam").await;
        let logs = Logs::capture();
        let key = w.keys.add(&adam, "laptop", ADAM_KEY).await.unwrap();
        w.keys.remove(&adam, key.id).await.unwrap();
        w.accounts
            .set_enabled(&admin, adam.id, false)
            .await
            .unwrap();
        w.accounts.set_enabled(&admin, adam.id, true).await.unwrap();
        w.accounts.delete_user(&admin, adam.id).await.unwrap();
        let eve = w.member("eve").await;
        w.accounts.delete_self(eve.id).await.unwrap();

        let fingerprint = key.public_key.fingerprint();
        let shown: Vec<_> = logs
            .lines()
            .into_iter()
            .map(|line| line.split(": ").nth(1).unwrap().to_owned())
            .collect();
        assert_eq!(
            shown,
            [
                format!(
                    "added an SSH key owner=adam key={} label=\"laptop\" fingerprint=\"{fingerprint}\"",
                    key.id
                ),
                format!("removed an SSH key owner=adam key={}", key.id),
                "disabled a user admin=root user=adam".to_owned(),
                "enabled a user admin=root user=adam".to_owned(),
                "deleted a user user=adam by=root".to_owned(),
                "added a user at their first sign-in user=eve role=Member".to_owned(),
                "deleted a user user=eve by=eve".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn login_requires_a_role() {
        let w = World::new();
        assert!(matches!(
            w.accounts
                .login(PROVIDER, identity("s1", "adam", None))
                .await,
            Err(Error::Forbidden)
        ));
        assert_eq!(w.users.by_subject("test:s1").await.unwrap(), None);
        let admin = w
            .accounts
            .login(PROVIDER, identity("s2", "root", Some(Role::Admin)))
            .await
            .unwrap();
        assert_eq!(admin.role, Role::Admin);
    }

    #[tokio::test]
    async fn login_assigns_unique_stable_handles() {
        let w = World::new();
        let first = w
            .accounts
            .login(PROVIDER, identity("s1", "adam", Some(Role::Member)))
            .await
            .unwrap();
        let second = w
            .accounts
            .login(PROVIDER, identity("s2", "Adam", Some(Role::Member)))
            .await
            .unwrap();
        let third = w
            .accounts
            .login(PROVIDER, identity("s3", "ADAM", Some(Role::Member)))
            .await
            .unwrap();
        assert_eq!(
            (
                first.handle.as_str(),
                second.handle.as_str(),
                third.handle.as_str()
            ),
            ("adam", "adam-2", "adam-3")
        );
        assert_eq!(first.role, Role::Member);

        let again = w
            .accounts
            .login(PROVIDER, identity("s1", "renamed", Some(Role::Admin)))
            .await
            .unwrap();
        assert_eq!((again.handle.as_str(), again.role), ("adam", Role::Admin));
        assert_eq!(again.id, first.id);
        assert_eq!(again.email.as_deref(), Some("renamed@example.com"));
        assert_eq!(w.users.get(first.id).await.unwrap(), Some(again));
    }

    #[tokio::test]
    async fn each_login_refreshes_the_picture() {
        let w = World::new();
        let with_picture = |url: Option<&str>| Identity {
            picture: url.map(|url| PictureUrl::parse(url).unwrap()),
            ..identity("s1", "adam", Some(Role::Member))
        };
        let mut seen = Vec::new();
        for url in [
            Some("https://idp.example.com/a.png"),
            Some("https://idp.example.com/b.png"),
            None,
        ] {
            let user = w.accounts.login(PROVIDER, with_picture(url)).await.unwrap();
            assert_eq!(w.users.get(user.id).await.unwrap(), Some(user.clone()));
            seen.push(user.picture.map(String::from));
        }
        assert_eq!(
            seen,
            [
                Some("https://idp.example.com/a.png".to_owned()),
                Some("https://idp.example.com/b.png".to_owned()),
                None
            ]
        );
    }

    #[tokio::test]
    async fn the_same_subject_from_two_providers_is_two_users() {
        let w = World::new();
        let member = || identity("s1", "adam", Some(Role::Member));
        let local = w.accounts.login("local", member()).await.unwrap();
        let oidc = w.accounts.login("oidc", member()).await.unwrap();
        assert_ne!(local.id, oidc.id);
        assert_eq!(
            (local.subject.as_str(), oidc.subject.as_str()),
            ("local:s1", "oidc:s1")
        );
    }

    #[tokio::test]
    async fn disabled_user_cannot_login() {
        let w = World::new();
        let root = w.admin("root").await;
        let eve = w.member("eve").await;
        w.accounts
            .set_enabled(&admin_proof(&root), eve.id, false)
            .await
            .unwrap();
        assert!(matches!(
            w.accounts
                .login(PROVIDER, identity("eve", "eve", Some(Role::Member)))
                .await,
            Err(Error::Inactive(_))
        ));
        assert!(matches!(
            w.accounts.require_active(eve.id).await,
            Err(Error::Inactive(_))
        ));

        w.accounts
            .set_enabled(&admin_proof(&root), eve.id, true)
            .await
            .unwrap();
        let back = w
            .accounts
            .login(PROVIDER, identity("eve", "eve", Some(Role::Member)))
            .await
            .unwrap();
        assert_eq!(back.id, eve.id);
        assert_eq!(w.accounts.require_active(eve.id).await.unwrap(), back);
    }

    #[tokio::test]
    async fn losing_every_role_disables_the_user() {
        let w = World::new();
        let adam = w
            .accounts
            .login(PROVIDER, identity("s1", "adam", Some(Role::Member)))
            .await
            .unwrap();
        assert!(matches!(
            w.accounts
                .login(PROVIDER, identity("s1", "adam", None))
                .await,
            Err(Error::Forbidden)
        ));
        assert_eq!(
            w.users.by_subject("test:s1").await.unwrap().unwrap().status,
            UserStatus::Disabled
        );
        assert!(matches!(
            w.accounts
                .login(PROVIDER, identity("s1", "adam", Some(Role::Member)))
                .await,
            Err(Error::Inactive(_))
        ));

        let root = w.admin("root").await;
        w.accounts
            .set_enabled(&admin_proof(&root), adam.id, true)
            .await
            .unwrap();
        assert_eq!(
            w.accounts
                .login(PROVIDER, identity("s1", "adam", Some(Role::Member)))
                .await
                .unwrap()
                .status,
            UserStatus::Active
        );
    }

    #[tokio::test]
    async fn admins_list_users_and_enable_only_existing_ones() {
        let w = World::new();
        let adam = w.member("adam").await;
        let root = w.admin("root").await;
        let by = admin_proof(&root);
        assert_eq!(w.accounts.require_active(root.id).await.unwrap(), root);
        assert_eq!(
            w.accounts.list(&by).await.unwrap(),
            vec![adam, root.clone()]
        );
        assert!(matches!(
            w.accounts
                .set_enabled(&by, UserId(Uuid::new_v4()), false)
                .await,
            Err(Error::NotFound(_))
        ));
    }

    async fn owning_everything(w: &World, handle: &str, key: &str) -> User {
        let user = w.member(handle).await;
        w.entry(&user, variable("A_KEY"), "value", true).await;
        w.entry(&user, file(".ssh/id"), "key", true).await;
        w.sandbox(&user, "main").await;
        w.sandbox(&user, "dev").await;
        w.keys.add(&user, "laptop", key).await.unwrap();
        let main = sandbox_name("main");
        let id = w.setup.of_sandbox(&user, &main).await.unwrap()[0]
            .view
            .entry
            .id;
        w.setup
            .set_override(&user, &main, id, Some(bytes("main only")))
            .await
            .unwrap();
        user
    }

    async fn owns_nothing(w: &World, user: &User) {
        assert_eq!(w.users.get(user.id).await.unwrap(), None);
        assert_eq!(w.users.by_handle(&user.handle).await.unwrap(), None);
        assert_eq!(w.sandboxes.list(user).await.unwrap(), []);
        assert_eq!(w.keys.list(user).await.unwrap(), []);
        assert_eq!(w.setup.list(user).await.unwrap(), []);
    }

    #[tokio::test]
    async fn deleting_a_user_removes_everything_they_own_even_after_a_failure() {
        let w = World::new();
        let by = admin_proof(&w.admin("root").await);
        let eve = owning_everything(&w, "eve", EVE_KEY).await;
        let adam = owning_everything(&w, "adam", ADAM_KEY).await;
        let eves: Vec<_> = w.sandboxes.list(&eve).await.unwrap();

        w.engine.fail_deletes_after(Some(1));
        assert!(matches!(
            w.accounts.delete_user(&by, eve.id).await,
            Err(Error::Internal { .. })
        ));
        assert!(matches!(
            w.accounts.require_active(eve.id).await,
            Err(Error::Inactive(_))
        ));
        assert_eq!(
            w.access.arrive("dev.eve").await.unwrap(),
            Arrival::Refused("this account is being deleted".to_owned())
        );
        assert_eq!(w.sandboxes.list(&eve).await.unwrap().len(), 1);

        w.engine.fail_deletes_after(None);
        w.accounts.delete_user(&by, eve.id).await.unwrap();
        owns_nothing(&w, &eve).await;
        for view in &eves {
            assert!(matches!(
                w.engine.status(&view.sandbox.id).await,
                Err(Error::NotFound(_))
            ));
        }
        assert_eq!(w.provider.forgotten(), ["eve"]);
        assert!(matches!(
            w.accounts.delete_user(&by, eve.id).await,
            Err(Error::NotFound(_))
        ));

        assert_eq!(w.sandboxes.list(&adam).await.unwrap().len(), 2);
        assert_eq!(w.keys.list(&adam).await.unwrap().len(), 1);
        assert_eq!(w.setup.list(&adam).await.unwrap().len(), 2);
        assert_eq!(w.secrets.count(), 3, "only adam's values are left");
        assert!(w.accounts.require_active(adam.id).await.is_ok());
    }

    #[tokio::test]
    async fn deleting_an_identity_deletes_its_user_and_frees_the_username() {
        let w = World::new();
        let by = admin_proof(&w.admin("root").await);
        let eve = owning_everything(&w, "eve", EVE_KEY).await;

        assert!(
            w.accounts
                .delete_identity(&by, PROVIDER, "eve")
                .await
                .unwrap()
        );
        owns_nothing(&w, &eve).await;
        assert_eq!(w.provider.forgotten(), ["eve"]);

        let again = owning_everything(&w, "eve", EVE_KEY).await;
        assert_ne!(again.id, eve.id);
        assert_eq!(again.handle, eve.handle);
        assert!(w.access.authenticate("main.eve", EVE_KEY).await.unwrap());
    }

    #[tokio::test]
    async fn an_identity_that_never_logged_in_is_only_forgotten() {
        let w = World::new();
        let by = admin_proof(&w.admin("root").await);
        let before = w.users.list().await.unwrap();
        assert!(
            !w.accounts
                .delete_identity(&by, PROVIDER, "never")
                .await
                .unwrap()
        );
        assert!(
            !w.accounts
                .delete_identity(&by, "gone", "never")
                .await
                .unwrap()
        );
        assert_eq!(w.provider.forgotten(), ["never"]);
        assert_eq!(w.users.list().await.unwrap(), before);
    }

    #[tokio::test]
    async fn users_delete_themselves() {
        let w = World::new();
        let eve = owning_everything(&w, "eve", EVE_KEY).await;
        w.accounts.delete_self(eve.id).await.unwrap();
        owns_nothing(&w, &eve).await;
        assert_eq!(w.provider.forgotten(), ["eve"]);
    }

    #[tokio::test]
    async fn a_self_deletion_that_failed_is_finished_by_the_same_user() {
        let w = World::new();
        let eve = owning_everything(&w, "eve", EVE_KEY).await;
        w.engine.fail_deletes_after(Some(1));
        assert!(matches!(
            w.accounts.delete_self(eve.id).await,
            Err(Error::Internal { .. })
        ));
        assert_eq!(
            w.users.get(eve.id).await.unwrap().unwrap().status,
            UserStatus::Deleting
        );

        w.engine.fail_deletes_after(None);
        w.accounts.delete_self(eve.id).await.unwrap();
        owns_nothing(&w, &eve).await;
        assert_eq!(w.provider.forgotten(), ["eve"]);
    }

    #[tokio::test]
    async fn a_user_being_deleted_cannot_log_in_ssh_or_be_enabled() {
        let w = World::new();
        let by = admin_proof(&w.admin("root").await);
        let eve = owning_everything(&w, "eve", EVE_KEY).await;
        w.engine.fail_deletes_after(Some(0));
        assert!(w.accounts.delete_user(&by, eve.id).await.is_err());

        assert!(matches!(
            w.accounts
                .login(PROVIDER, identity("eve", "eve", Some(Role::Member)))
                .await,
            Err(Error::Inactive(_))
        ));
        assert!(matches!(
            w.accounts.require_active(eve.id).await,
            Err(Error::Inactive(_))
        ));
        assert_eq!(
            w.access.arrive("main.eve").await.unwrap(),
            Arrival::Refused("this account is being deleted".to_owned())
        );
        for enabled in [true, false] {
            assert!(matches!(
                w.accounts.set_enabled(&by, eve.id, enabled).await,
                Err(Error::Conflict(_))
            ));
        }
        assert!(matches!(
            w.accounts
                .login(PROVIDER, identity("eve", "eve", None))
                .await,
            Err(Error::Forbidden)
        ));
        assert_eq!(
            w.users.get(eve.id).await.unwrap().unwrap().status,
            UserStatus::Deleting
        );
    }

    #[tokio::test]
    async fn a_disabled_user_cannot_delete_themselves_but_an_admin_can() {
        let w = World::new();
        let by = admin_proof(&w.admin("root").await);
        let eve = owning_everything(&w, "eve", EVE_KEY).await;
        w.accounts.set_enabled(&by, eve.id, false).await.unwrap();
        assert!(matches!(
            w.accounts.delete_self(eve.id).await,
            Err(Error::Forbidden)
        ));
        assert_eq!(w.sandboxes.list(&eve).await.unwrap().len(), 2);
        assert_eq!(w.keys.list(&eve).await.unwrap().len(), 1);
        assert_eq!(
            w.users.get(eve.id).await.unwrap().unwrap().status,
            UserStatus::Disabled
        );

        w.accounts.delete_user(&by, eve.id).await.unwrap();
        owns_nothing(&w, &eve).await;
    }
}
