use std::net::Ipv4Addr;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::domain::{
    Exposures, Handle, Hostname, HostnameTemplates, ReachRequest, Sandbox, SandboxDefaults,
    SandboxId, SandboxName, SshKey, SshPublicKey, TokenHash, User, UserId,
};
use crate::{Error, Result};

#[async_trait]
pub trait UserRepo: Send + Sync {
    async fn by_subject(&self, subject: &str) -> Result<Option<User>>;
    async fn by_handle(&self, handle: &Handle) -> Result<Option<User>>;
    async fn get(&self, id: UserId) -> Result<Option<User>>;
    async fn insert(&self, user: &User) -> Result<()>;
    /// Leaves the user's `hostname_templates`, which `set_hostname_templates` changes.
    async fn update(&self, user: &User) -> Result<()>;
    async fn list(&self) -> Result<Vec<User>>;
    /// Whether the user existed.
    async fn delete(&self, id: UserId) -> Result<bool>;
    /// Whether the user lets `corral delete` inside their sandboxes schedule a deletion.
    async fn deletes_from_inside(&self, id: UserId) -> Result<bool>;
    /// Does nothing unless the user exists.
    async fn set_deletes_from_inside(&self, id: UserId, allowed: bool) -> Result<()>;
    /// The defaults the user picked, if they ever did.
    async fn sandbox_defaults(&self, id: UserId) -> Result<Option<SandboxDefaults>>;
    /// Does nothing unless the user exists.
    async fn set_sandbox_defaults(&self, id: UserId, defaults: &SandboxDefaults) -> Result<()>;
    /// With `None`, the user's hostnames come from the settings' templates. Does nothing unless
    /// the user exists.
    async fn set_hostname_templates(
        &self,
        id: UserId,
        templates: Option<&HostnameTemplates>,
    ) -> Result<()>;
}

#[async_trait]
pub trait KeyRepo: Send + Sync {
    async fn list(&self, user: UserId) -> Result<Vec<SshKey>>;
    async fn insert(&self, key: &SshKey) -> Result<()>;
    async fn delete(&self, user: UserId, id: Uuid) -> Result<bool>;
    async fn by_public_key(&self, public_key: &SshPublicKey) -> Result<Option<SshKey>>;
}

/// Which sandboxes a setup change reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changed<'a> {
    Sandboxes(&'a [SandboxId]),
    Every,
}

#[async_trait]
pub trait SandboxRepo: Send + Sync {
    async fn list(&self, owner: UserId) -> Result<Vec<Sandbox>>;
    async fn list_all(&self) -> Result<Vec<Sandbox>>;
    async fn by_name(&self, owner: UserId, name: &SandboxName) -> Result<Option<Sandbox>>;
    /// Refuses with `LimitReached` when the owner already has `max_per_owner` sandboxes, checked
    /// atomically with the insert. The sandbox starts without exposures, which `set_exposures`
    /// gives it.
    async fn insert(&self, sandbox: &Sandbox, max_per_owner: usize) -> Result<()>;
    async fn delete(&self, owner: UserId, name: &SandboxName) -> Result<bool>;
    /// The sandbox the owner picked as default, if it still exists.
    async fn default_id(&self, owner: UserId) -> Result<Option<SandboxId>>;
    /// Does nothing unless `id` is one of the owner's sandboxes.
    async fn set_default(&self, owner: UserId, id: &SandboxId) -> Result<()>;
    /// Sets the sandbox's `started_at`, its `reach_applied` to the reach that start applied, its
    /// `connector_applied` to whether that start ran a connector, and the token of that start in
    /// place of any earlier one. Does nothing unless the sandbox exists.
    async fn record_start(
        &self,
        id: &SandboxId,
        at: DateTime<Utc>,
        token: &TokenHash,
        reach: Option<&ReachRequest>,
        connector: bool,
    ) -> Result<()>;
    /// Sets `setup_changed_at` of each of the sandboxes that exists.
    async fn record_setup_change(&self, which: Changed<'_>, at: DateTime<Utc>) -> Result<()>;
    /// Leaves the sandbox without a token.
    async fn revoke_token(&self, id: &SandboxId) -> Result<()>;
    async fn by_token(&self, token: &TokenHash) -> Result<Option<Sandbox>>;
    /// Schedules the sandbox's deletion, or with `None` cancels it. Does nothing unless the
    /// sandbox exists.
    async fn set_delete_at(&self, id: &SandboxId, at: Option<DateTime<Utc>>) -> Result<()>;
    /// Every sandbox whose deletion is due at `now`, oldest first.
    async fn due_for_deletion(&self, now: DateTime<Utc>) -> Result<Vec<Sandbox>>;
    /// Keeps the reach the sandbox asks for, or with `None` removes it, and sets its
    /// `reach_changed_at`. A sandbox holds reach while it asks for one or its `reach_applied`
    /// has one. With `max_per_member`, a sandbox that holds none whose owner already has that
    /// many that do is refused with `past_reach_allowance`, checked atomically with the change.
    /// Does nothing unless the sandbox exists.
    async fn set_reach(
        &self,
        id: &SandboxId,
        reach: Option<&ReachRequest>,
        at: DateTime<Utc>,
        max_per_member: Option<usize>,
    ) -> Result<()>;
    /// Keeps `exposures` in place of the sandbox's. With `max_per_member`, a change that exposes
    /// more ports than the sandbox did is refused with `past_exposure_allowance` when its owner
    /// would expose more than that many, checked atomically with the change. A hostname or a
    /// private address another sandbox holds is refused with `Conflict`, even when that one
    /// takes it at the same moment. Does nothing unless the sandbox exists.
    async fn set_exposures(
        &self,
        id: &SandboxId,
        exposures: &Exposures,
        max_per_member: Option<usize>,
    ) -> Result<()>;
    /// Every hostname some sandbox exposes a port at.
    async fn hostnames_taken(&self) -> Result<Vec<Hostname>>;
    /// Every private address some sandbox holds.
    async fn private_addresses_taken(&self) -> Result<Vec<Ipv4Addr>>;
    /// What a client adapter of the front door last kept for the sandbox.
    async fn client_state(&self, id: &SandboxId, client: &str) -> Result<Option<String>>;
    /// Keeps `state` for the client adapter in place of what it kept before. Does nothing unless
    /// the sandbox exists.
    async fn set_client_state(&self, id: &SandboxId, client: &str, state: &str) -> Result<()>;
}

/// What `SandboxRepo::set_reach` refuses with past the allowance.
#[must_use]
pub fn past_reach_allowance(max_per_member: usize) -> Error {
    let sandboxes = if max_per_member == 1 {
        "sandbox"
    } else {
        "sandboxes"
    };
    Error::LimitReached(format!(
        "you already have {max_per_member} {sandboxes} with reach, the most this Corral allows"
    ))
}

/// What `SandboxRepo::set_exposures` refuses with past the allowance.
#[must_use]
pub fn past_exposure_allowance(max_per_member: usize) -> Error {
    let ports = if max_per_member == 1 { "port" } else { "ports" };
    Error::LimitReached(format!(
        "you already expose {max_per_member} {ports}, the most this Corral allows"
    ))
}
