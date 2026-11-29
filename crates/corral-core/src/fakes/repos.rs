use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::lock;
use crate::domain::{
    Exposure, Exposures, Handle, Hostname, HostnameTemplates, ReachRequest, Sandbox,
    SandboxDefaults, SandboxId, SandboxName, SshKey, SshPublicKey, TokenHash, User, UserId,
};
use crate::ports::{
    Changed, KeyRepo, SandboxRepo, UserRepo, past_exposure_allowance, past_reach_allowance,
};
use crate::{Error, Result};

#[derive(Default)]
pub struct MemoryUserRepo {
    users: Mutex<Vec<User>>,
    sandbox_defaults: Mutex<BTreeMap<UserId, SandboxDefaults>>,
    deleting_from_inside: Mutex<BTreeMap<UserId, bool>>,
}

#[derive(Default)]
pub struct MemoryKeyRepo {
    keys: Mutex<Vec<SshKey>>,
}

#[derive(Default)]
pub struct MemorySandboxRepo {
    sandboxes: Mutex<Vec<Sandbox>>,
    defaults: Mutex<BTreeMap<UserId, SandboxId>>,
    tokens: Mutex<BTreeMap<SandboxId, TokenHash>>,
    client_states: Mutex<BTreeMap<(SandboxId, String), String>>,
}

fn hostname_of(exposure: &Exposure) -> Option<&Hostname> {
    match exposure {
        Exposure::Hostname { hostname, .. } => Some(hostname),
        Exposure::Private { .. } => None,
    }
}

fn find<T: Clone>(items: &Mutex<Vec<T>>, matches: impl Fn(&T) -> bool) -> Option<T> {
    lock(items).iter().find(|item| matches(item)).cloned()
}

fn oldest_first<T: Clone, K: Ord>(
    items: &Mutex<Vec<T>>,
    keep: impl Fn(&T) -> bool,
    created_at: impl Fn(&T) -> K,
) -> Vec<T> {
    let mut kept: Vec<T> = lock(items)
        .iter()
        .filter(|item| keep(item))
        .cloned()
        .collect();
    kept.sort_by_key(created_at);
    kept
}

#[async_trait]
impl UserRepo for MemoryUserRepo {
    async fn by_subject(&self, subject: &str) -> Result<Option<User>> {
        Ok(find(&self.users, |u| u.subject == subject))
    }

    async fn by_handle(&self, handle: &Handle) -> Result<Option<User>> {
        Ok(find(&self.users, |u| u.handle == *handle))
    }

    async fn get(&self, id: UserId) -> Result<Option<User>> {
        Ok(find(&self.users, |u| u.id == id))
    }

    async fn insert(&self, user: &User) -> Result<()> {
        let mut users = lock(&self.users);
        if users
            .iter()
            .any(|u| u.id == user.id || u.subject == user.subject || u.handle == user.handle)
        {
            return Err(Error::Conflict(format!(
                "user {} already exists",
                user.handle
            )));
        }
        users.push(user.clone());
        Ok(())
    }

    async fn update(&self, user: &User) -> Result<()> {
        let mut users = lock(&self.users);
        if users
            .iter()
            .any(|u| u.id != user.id && (u.subject == user.subject || u.handle == user.handle))
        {
            return Err(Error::Conflict(format!(
                "user {} already exists",
                user.handle
            )));
        }
        let stored = users
            .iter_mut()
            .find(|u| u.id == user.id)
            .ok_or_else(|| Error::NotFound(format!("user {}", user.handle)))?;
        *stored = User {
            hostname_templates: stored.hostname_templates.take(),
            ..user.clone()
        };
        Ok(())
    }

    async fn list(&self) -> Result<Vec<User>> {
        Ok(oldest_first(&self.users, |_| true, |u| u.created_at))
    }

    async fn delete(&self, id: UserId) -> Result<bool> {
        let mut users = lock(&self.users);
        let before = users.len();
        users.retain(|u| u.id != id);
        lock(&self.sandbox_defaults).remove(&id);
        lock(&self.deleting_from_inside).remove(&id);
        Ok(users.len() < before)
    }

    async fn deletes_from_inside(&self, id: UserId) -> Result<bool> {
        Ok(lock(&self.deleting_from_inside)
            .get(&id)
            .copied()
            .unwrap_or(false))
    }

    async fn set_deletes_from_inside(&self, id: UserId, allowed: bool) -> Result<()> {
        if lock(&self.users).iter().any(|u| u.id == id) {
            lock(&self.deleting_from_inside).insert(id, allowed);
        }
        Ok(())
    }

    async fn sandbox_defaults(&self, id: UserId) -> Result<Option<SandboxDefaults>> {
        Ok(lock(&self.sandbox_defaults).get(&id).cloned())
    }

    async fn set_sandbox_defaults(&self, id: UserId, defaults: &SandboxDefaults) -> Result<()> {
        if lock(&self.users).iter().any(|u| u.id == id) {
            lock(&self.sandbox_defaults).insert(id, defaults.clone());
        }
        Ok(())
    }

    async fn set_hostname_templates(
        &self,
        id: UserId,
        templates: Option<&HostnameTemplates>,
    ) -> Result<()> {
        if let Some(user) = lock(&self.users).iter_mut().find(|u| u.id == id) {
            user.hostname_templates = templates.cloned();
        }
        Ok(())
    }
}

#[async_trait]
impl KeyRepo for MemoryKeyRepo {
    async fn list(&self, user: UserId) -> Result<Vec<SshKey>> {
        Ok(oldest_first(
            &self.keys,
            |k| k.user_id == user,
            |k| k.created_at,
        ))
    }

    async fn insert(&self, key: &SshKey) -> Result<()> {
        let mut keys = lock(&self.keys);
        if keys
            .iter()
            .any(|k| k.id == key.id || k.public_key == key.public_key)
        {
            return Err(Error::Conflict(format!(
                "key {} already registered",
                key.public_key.fingerprint()
            )));
        }
        keys.push(key.clone());
        Ok(())
    }

    async fn delete(&self, user: UserId, id: Uuid) -> Result<bool> {
        let mut keys = lock(&self.keys);
        let before = keys.len();
        keys.retain(|k| !(k.user_id == user && k.id == id));
        Ok(keys.len() < before)
    }

    async fn by_public_key(&self, public_key: &SshPublicKey) -> Result<Option<SshKey>> {
        Ok(find(&self.keys, |k| k.public_key == *public_key))
    }
}

#[async_trait]
impl SandboxRepo for MemorySandboxRepo {
    async fn list(&self, owner: UserId) -> Result<Vec<Sandbox>> {
        Ok(oldest_first(
            &self.sandboxes,
            |s| s.owner == owner,
            |s| s.created_at,
        ))
    }

    async fn list_all(&self) -> Result<Vec<Sandbox>> {
        Ok(oldest_first(&self.sandboxes, |_| true, |s| s.created_at))
    }

    async fn by_name(&self, owner: UserId, name: &SandboxName) -> Result<Option<Sandbox>> {
        Ok(find(&self.sandboxes, |s| {
            s.owner == owner && s.name == *name
        }))
    }

    async fn insert(&self, sandbox: &Sandbox, max_per_owner: usize) -> Result<()> {
        let mut sandboxes = lock(&self.sandboxes);
        if sandboxes
            .iter()
            .any(|s| s.id == sandbox.id || (s.owner == sandbox.owner && s.name == sandbox.name))
        {
            return Err(Error::Conflict(format!(
                "sandbox {} already exists",
                sandbox.name
            )));
        }
        if sandboxes
            .iter()
            .filter(|s| s.owner == sandbox.owner)
            .count()
            >= max_per_owner
        {
            return Err(Error::LimitReached(format!(
                "at most {max_per_owner} sandboxes per user"
            )));
        }
        sandboxes.push(Sandbox {
            exposures: Exposures::default(),
            ..sandbox.clone()
        });
        Ok(())
    }

    async fn delete(&self, owner: UserId, name: &SandboxName) -> Result<bool> {
        let mut sandboxes = lock(&self.sandboxes);
        let before = sandboxes.len();
        sandboxes.retain(|s| !(s.owner == owner && s.name == *name));
        lock(&self.tokens).retain(|id, _| sandboxes.iter().any(|s| s.id == *id));
        lock(&self.client_states).retain(|(id, _), _| sandboxes.iter().any(|s| s.id == *id));
        Ok(sandboxes.len() < before)
    }

    async fn default_id(&self, owner: UserId) -> Result<Option<SandboxId>> {
        let picked = lock(&self.defaults).get(&owner).cloned();
        Ok(picked.filter(|id| lock(&self.sandboxes).iter().any(|s| s.id == *id)))
    }

    async fn set_default(&self, owner: UserId, id: &SandboxId) -> Result<()> {
        let theirs = lock(&self.sandboxes)
            .iter()
            .any(|s| s.owner == owner && s.id == *id);
        if theirs {
            lock(&self.defaults).insert(owner, id.clone());
        }
        Ok(())
    }

    async fn record_start(
        &self,
        id: &SandboxId,
        at: DateTime<Utc>,
        token: &TokenHash,
        reach: Option<&ReachRequest>,
        connector: bool,
    ) -> Result<()> {
        if let Some(sandbox) = lock(&self.sandboxes).iter_mut().find(|s| s.id == *id) {
            sandbox.started_at = Some(at);
            sandbox.reach_applied = reach.cloned();
            sandbox.connector_applied = connector;
            lock(&self.tokens).insert(id.clone(), token.clone());
        }
        Ok(())
    }

    async fn record_setup_change(&self, which: Changed<'_>, at: DateTime<Utc>) -> Result<()> {
        for sandbox in lock(&self.sandboxes).iter_mut() {
            let reached = match which {
                Changed::Sandboxes(ids) => ids.contains(&sandbox.id),
                Changed::Every => true,
            };
            if reached {
                sandbox.setup_changed_at = Some(at);
            }
        }
        Ok(())
    }

    async fn revoke_token(&self, id: &SandboxId) -> Result<()> {
        lock(&self.tokens).remove(id);
        Ok(())
    }

    async fn by_token(&self, token: &TokenHash) -> Result<Option<Sandbox>> {
        let id = lock(&self.tokens)
            .iter()
            .find(|(_, held)| *held == token)
            .map(|(id, _)| id.clone());
        Ok(id.and_then(|id| find(&self.sandboxes, |s| s.id == id)))
    }

    async fn set_delete_at(&self, id: &SandboxId, at: Option<DateTime<Utc>>) -> Result<()> {
        if let Some(sandbox) = lock(&self.sandboxes).iter_mut().find(|s| s.id == *id) {
            sandbox.delete_at = at;
        }
        Ok(())
    }

    async fn due_for_deletion(&self, now: DateTime<Utc>) -> Result<Vec<Sandbox>> {
        Ok(oldest_first(
            &self.sandboxes,
            |s| s.delete_at.is_some_and(|at| at <= now),
            |s| s.created_at,
        ))
    }

    async fn set_reach(
        &self,
        id: &SandboxId,
        reach: Option<&ReachRequest>,
        at: DateTime<Utc>,
        max_per_member: Option<usize>,
    ) -> Result<()> {
        let mut sandboxes = lock(&self.sandboxes);
        let Some(index) = sandboxes.iter().position(|s| s.id == *id) else {
            return Ok(());
        };
        let holds_reach = |s: &Sandbox| s.reach.is_some() || s.reach_applied.is_some();
        if let (Some(_), Some(max)) = (reach, max_per_member)
            && !holds_reach(&sandboxes[index])
        {
            let owner = sandboxes[index].owner;
            let with_reach = sandboxes
                .iter()
                .filter(|s| s.owner == owner && holds_reach(s))
                .count();
            if with_reach >= max {
                return Err(past_reach_allowance(max));
            }
        }
        let sandbox = &mut sandboxes[index];
        sandbox.reach = reach.cloned();
        sandbox.reach_changed_at = Some(at);
        Ok(())
    }

    async fn set_exposures(
        &self,
        id: &SandboxId,
        exposures: &Exposures,
        max_per_member: Option<usize>,
    ) -> Result<()> {
        let mut sandboxes = lock(&self.sandboxes);
        let Some(index) = sandboxes.iter().position(|s| s.id == *id) else {
            return Ok(());
        };
        let (owner, before) = (
            sandboxes[index].owner,
            sandboxes[index].exposures.ports.len(),
        );
        let others = || sandboxes.iter().filter(|s| s.id != *id);
        if let Some(max) = max_per_member {
            let elsewhere: usize = others()
                .filter(|s| s.owner == owner)
                .map(|s| s.exposures.ports.len())
                .sum();
            let after = exposures.ports.len();
            if after > before && elsewhere + after > max {
                return Err(past_exposure_allowance(max));
            }
        }
        for hostname in exposures.ports.iter().filter_map(hostname_of) {
            if others().any(|s| {
                s.exposures
                    .ports
                    .iter()
                    .filter_map(hostname_of)
                    .any(|h| h == hostname)
            }) {
                return Err(Error::Conflict(format!(
                    "hostname {hostname} is already taken"
                )));
            }
        }
        if let Some(address) = exposures.private_address
            && others().any(|s| s.exposures.private_address == Some(address))
        {
            return Err(Error::Conflict(format!(
                "private address {address} is already taken"
            )));
        }
        let mut kept = exposures.clone();
        kept.ports.sort_by_key(Exposure::port);
        sandboxes[index].exposures = kept;
        Ok(())
    }

    async fn hostnames_taken(&self) -> Result<Vec<Hostname>> {
        let mut taken: Vec<Hostname> = lock(&self.sandboxes)
            .iter()
            .flat_map(|s| s.exposures.ports.iter().filter_map(hostname_of).cloned())
            .collect();
        taken.sort();
        Ok(taken)
    }

    async fn private_addresses_taken(&self) -> Result<Vec<Ipv4Addr>> {
        let mut taken: Vec<Ipv4Addr> = lock(&self.sandboxes)
            .iter()
            .filter_map(|s| s.exposures.private_address)
            .collect();
        taken.sort();
        Ok(taken)
    }

    async fn client_state(&self, id: &SandboxId, client: &str) -> Result<Option<String>> {
        Ok(lock(&self.client_states)
            .get(&(id.clone(), client.to_owned()))
            .cloned())
    }

    async fn set_client_state(&self, id: &SandboxId, client: &str, state: &str) -> Result<()> {
        if lock(&self.sandboxes).iter().any(|s| s.id == *id) {
            lock(&self.client_states).insert((id.clone(), client.to_owned()), state.to_owned());
        }
        Ok(())
    }
}
