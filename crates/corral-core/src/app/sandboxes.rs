use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use tracing::{debug, info};
use ts_rs::TS;

use super::exposing::ExposureLocks;
use super::{Catalog, ImageOption, Settings, Setup, SizePreset};
use crate::domain::{
    Admin, EntryId, Exposures, Handle, ImageKey, ImageReference, Port, ReachRequest, Reached,
    Repository, Sandbox, SandboxDefaults, SandboxId, SandboxImage, SandboxName, SandboxStatus,
    SandboxToken, SizeKey, User, UserId,
};
use crate::ports::{
    ImageRegistry, Inspection, Readiness, SandboxEngine, SandboxRepo, SandboxSpec, Tunnels,
    UserRepo,
};
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    pub wake_deadline: Duration,
}

/// Without an image or a size, the owner's default. An image reference names an image of the
/// owner's choosing in place of a catalog image, where the catalog lets users name images.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct CreateSandbox {
    pub name: SandboxName,
    #[ts(optional)]
    pub image: Option<ImageKey>,
    #[ts(optional)]
    pub image_reference: Option<String>,
    #[ts(optional)]
    pub size: Option<SizeKey>,
    /// The setup entries to attach in place of those that apply to new sandboxes.
    #[ts(optional)]
    pub setup: Option<Vec<EntryId>>,
    /// What its first start clones into its home.
    #[ts(optional)]
    pub repository: Option<Repository>,
    /// The ports to reach it on from the home network.
    #[ts(optional)]
    pub reach: Option<ReachRequest>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxView {
    pub sandbox: Sandbox,
    pub owner: User,
    pub is_default: bool,
    pub status: SandboxStatus,
    /// Runs without the latest change to its setup, which a restart applies.
    pub stale_setup: bool,
    pub reach: Option<SandboxReach>,
    /// Runs without the connector that public reach, or a port it still exposes, gives it, which a
    /// restart adds.
    pub needs_connector: bool,
}

/// The reach a sandbox asks for, and what its engine has in force.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxReach {
    /// None once removed, while the reach in force lasts until the next start.
    pub requested: Option<ReachRequest>,
    /// None until a start applies a reach, or while the engine cannot say.
    pub reached: Option<Reached>,
    /// Runs without the latest change to its reach, which a restart applies.
    pub stale: bool,
}

/// A sandbox with what its engine reports about how it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxDetails {
    pub view: SandboxView,
    pub inspection: Inspection,
}

#[derive(Clone)]
pub struct Sandboxes {
    pub(super) repo: Arc<dyn SandboxRepo>,
    pub(super) users: Arc<dyn UserRepo>,
    pub(super) engine: Arc<dyn SandboxEngine>,
    registry: Arc<dyn ImageRegistry>,
    pub(super) setup: Setup,
    pub(super) settings: Settings,
    /// What exposing goes through, when the config sets a tunnel.
    pub(super) tunnels: Option<Arc<dyn Tunnels>>,
    pub(super) exposure_locks: ExposureLocks,
    timeouts: Timeouts,
}

/// The image and size a user's new sandboxes get unless they pick others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserDefaults {
    pub defaults: SandboxDefaults,
    /// They picked an image or a size the catalog no longer offers, and its first stands in.
    pub withdrawn: bool,
}

impl Sandboxes {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        repo: Arc<dyn SandboxRepo>,
        users: Arc<dyn UserRepo>,
        engine: Arc<dyn SandboxEngine>,
        registry: Arc<dyn ImageRegistry>,
        setup: Setup,
        settings: Settings,
        tunnels: Option<Arc<dyn Tunnels>>,
        timeouts: Timeouts,
    ) -> Self {
        Self {
            repo,
            users,
            engine,
            registry,
            setup,
            settings,
            tunnels,
            exposure_locks: ExposureLocks::default(),
            timeouts,
        }
    }

    pub async fn catalog(&self) -> Result<Catalog> {
        self.settings.catalog().await
    }

    /// How many sandboxes the owner may have: their allowance, else the limit.
    pub async fn max_sandboxes_for(&self, owner: &User) -> Result<usize> {
        self.settings.max_sandboxes_for(owner.id).await
    }

    /// The owner's picks, or the catalog's default in place of one it no longer offers or they
    /// never made.
    pub async fn defaults(&self, owner: &User) -> Result<UserDefaults> {
        self.defaults_in(&self.catalog().await?, owner).await
    }

    async fn defaults_in(&self, catalog: &Catalog, owner: &User) -> Result<UserDefaults> {
        let picked = self.users.sandbox_defaults(owner.id).await?;
        let image = picked
            .as_ref()
            .and_then(|picked| offered_image(catalog, &picked.image).ok());
        let size = picked
            .as_ref()
            .and_then(|picked| offered_size(catalog, &picked.size).ok());
        Ok(UserDefaults {
            withdrawn: picked.is_some() && (image.is_none() || size.is_none()),
            defaults: SandboxDefaults {
                image: image.unwrap_or(catalog.image(None)?).key.clone(),
                size: size.unwrap_or(catalog.size(None)?).key.clone(),
            },
        })
    }

    /// Refuses an image or a size the catalog does not offer.
    pub async fn set_defaults(&self, owner: &User, defaults: &SandboxDefaults) -> Result<()> {
        let catalog = self.catalog().await?;
        offered_image(&catalog, &defaults.image)
            .and(offered_size(&catalog, &defaults.size))
            .inspect_err(refused("set_defaults", owner))?;
        self.users.set_sandbox_defaults(owner.id, defaults).await
    }

    pub async fn create(&self, owner: &User, request: CreateSandbox) -> Result<SandboxView> {
        let mut sandbox = self
            .provision(owner, request)
            .await
            .inspect_err(refused("create", owner))?;
        // The sandbox exists whether or not it starts; its view reports where the start got.
        let _ = self.start_within(&mut sandbox, Duration::ZERO).await;
        let is_default = self.is_default(&sandbox).await?;
        Ok(self.view(sandbox, owner.clone(), is_default).await)
    }

    /// The owner's sandbox `name`, provisioned from their defaults, unstarted, when they have none
    /// by that name.
    pub async fn find_or_create(&self, owner: &User, name: &SandboxName) -> Result<Sandbox> {
        if let Some(sandbox) = self.repo.by_name(owner.id, name).await? {
            return Ok(sandbox);
        }
        let request = CreateSandbox {
            name: name.clone(),
            image: None,
            image_reference: None,
            size: None,
            setup: None,
            repository: None,
            reach: None,
        };
        match self.provision(owner, request).await {
            // Another login made it first.
            Err(Error::Conflict(_)) => self.find(owner, name).await,
            provisioned => provisioned.inspect_err(refused("create", owner)),
        }
    }

    async fn provision(&self, owner: &User, request: CreateSandbox) -> Result<Sandbox> {
        let catalog = self.catalog().await?;
        let offer = self.settings.reach().await?;
        let public = self.settings.public().await?;
        if let Some(reach) = &request.reach {
            offer.check(reach)?;
        }
        let UserDefaults { defaults, .. } = self.defaults_in(&catalog, owner).await?;
        let image = match (request.image_reference, request.image) {
            (Some(_), Some(_)) => {
                return Err(Error::Invalid(
                    "a sandbox takes a catalog image or an image reference, not both".to_owned(),
                ));
            }
            (Some(reference), None) => {
                SandboxImage::Named(self.named_image(&catalog, &reference).await?)
            }
            (None, key) => SandboxImage::Catalog(
                offered_image(&catalog, key.as_ref().unwrap_or(&defaults.image))?
                    .key
                    .clone(),
            ),
        };
        let size = offered_size(&catalog, request.size.as_ref().unwrap_or(&defaults.size))?;
        let mut sandbox = Sandbox {
            id: SandboxId::generate(&owner.handle, &request.name),
            owner: owner.id,
            name: request.name,
            image,
            size: size.key.clone(),
            created_at: Utc::now(),
            started_at: None,
            setup_changed_at: None,
            delete_at: None,
            repository: request.repository,
            reach: None,
            reach_changed_at: None,
            reach_applied: None,
            connector_applied: false,
            exposures: Exposures::default(),
        };
        self.repo
            .insert(&sandbox, self.max_sandboxes_for(owner).await?)
            .await?;
        let prepared = async {
            if let Some(reach) = request.reach {
                let max = Some(offer.max_per_member);
                self.repo
                    .set_reach(&sandbox.id, Some(&reach), sandbox.created_at, max)
                    .await?;
                sandbox.reach = Some(reach);
                sandbox.reach_changed_at = Some(sandbox.created_at);
            }
            self.setup
                .attach_new(&sandbox, request.setup.as_deref())
                .await
        };
        if let Err(error) = prepared.await {
            self.forget(&sandbox).await?;
            return Err(error);
        }
        let spec = spec_of(
            &catalog,
            &sandbox,
            owner.handle.clone(),
            offer.enabled,
            public.enabled,
        )
        .expect("the catalog offers what the sandbox was just made from");
        if let Err(error) = self.engine.create(&sandbox.id, &spec).await {
            let _ = self.engine.delete(&sandbox.id).await;
            self.forget(&sandbox).await?;
            return Err(error);
        }
        info!(
            sandbox = %sandbox.id.0,
            owner = %owner.handle,
            name = %sandbox.name,
            image = %sandbox.image,
            size = %sandbox.size,
            "created a sandbox"
        );
        Ok(sandbox)
    }

    pub async fn list(&self, owner: &User) -> Result<Vec<SandboxView>> {
        let sandboxes = self.repo.list(owner.id).await?;
        let default = self.default_among(owner.id, &sandboxes).await?;
        let mut views = Vec::with_capacity(sandboxes.len());
        for sandbox in sandboxes {
            let is_default = Some(&sandbox.id) == default.as_ref();
            views.push(self.view(sandbox, owner.clone(), is_default).await);
        }
        Ok(views)
    }

    pub async fn get(&self, owner: &User, name: &SandboxName) -> Result<SandboxView> {
        let sandbox = self.find(owner, name).await?;
        let is_default = self.is_default(&sandbox).await?;
        Ok(self.view(sandbox, owner.clone(), is_default).await)
    }

    pub async fn list_all(&self, _: &Admin) -> Result<Vec<SandboxView>> {
        let owners: HashMap<UserId, User> = self
            .users
            .list()
            .await?
            .into_iter()
            .map(|user| (user.id, user))
            .collect();
        let sandboxes = self.repo.list_all().await?;
        let mut defaults = HashMap::new();
        for sandbox in &sandboxes {
            if let Entry::Vacant(slot) = defaults.entry(sandbox.owner) {
                slot.insert(self.default_among(sandbox.owner, &sandboxes).await?);
            }
        }
        let mut views = Vec::with_capacity(sandboxes.len());
        for sandbox in sandboxes {
            let owner = owners.get(&sandbox.owner).cloned().ok_or_else(|| {
                Error::internal("store", format!("sandbox {} has no owner", sandbox.id.0))
            })?;
            let is_default = defaults[&sandbox.owner].as_ref() == Some(&sandbox.id);
            views.push(self.view(sandbox, owner, is_default).await);
        }
        Ok(views)
    }

    pub async fn owner(&self, _: &Admin, handle: &Handle) -> Result<User> {
        self.users
            .by_handle(handle)
            .await?
            .ok_or_else(|| Error::NotFound(format!("user {handle}")))
    }

    pub async fn inspect(
        &self,
        admin: &Admin,
        owner: &Handle,
        name: &SandboxName,
    ) -> Result<SandboxDetails> {
        let owner = self.owner(admin, owner).await?;
        let view = self.get(&owner, name).await?;
        let inspection = self.engine.inspect(&view.sandbox.id).await?;
        Ok(SandboxDetails { view, inspection })
    }

    pub async fn delete(&self, owner: &User, name: &SandboxName) -> Result<()> {
        let sandbox = self
            .find(owner, name)
            .await
            .inspect_err(refused("delete", owner))?;
        self.remove(&sandbox).await
    }

    pub(crate) async fn delete_all(&self, owner: UserId) -> Result<()> {
        for sandbox in self.repo.list(owner).await? {
            self.remove(&sandbox).await?;
        }
        Ok(())
    }

    /// Takes its tunnel down, deletes the sandbox from the engine, home included, then forgets
    /// it, holding its exposures throughout so that none is made meanwhile.
    pub(super) async fn remove(&self, sandbox: &Sandbox) -> Result<()> {
        let Some((_held, mut sandbox)) = self.hold_exposures(sandbox).await? else {
            return Ok(());
        };
        self.take_tunnel_down(&mut sandbox).await?;
        self.engine.delete(&sandbox.id).await?;
        self.forget(&sandbox).await?;
        info!(sandbox = %sandbox.id.0, "deleted a sandbox");
        Ok(())
    }

    async fn forget(&self, sandbox: &Sandbox) -> Result<()> {
        self.setup.forget_sandbox(sandbox).await?;
        self.repo.delete(sandbox.owner, &sandbox.name).await?;
        Ok(())
    }

    pub async fn wake(&self, owner: &User, name: &SandboxName) -> Result<Readiness> {
        let woken = async {
            let mut sandbox = self.find(owner, name).await?;
            self.start_within(&mut sandbox, self.timeouts.wake_deadline)
                .await
        };
        woken.await.inspect_err(refused("wake", owner))
    }

    pub async fn stop(&self, owner: &User, name: &SandboxName) -> Result<()> {
        let sandbox = self
            .find(owner, name)
            .await
            .inspect_err(refused("stop", owner))?;
        self.halt(&sandbox).await?;
        info!(sandbox = %sandbox.id.0, "put a sandbox to sleep");
        Ok(())
    }

    pub async fn restart(&self, owner: &User, name: &SandboxName) -> Result<()> {
        let restarted = async {
            let mut sandbox = self.find(owner, name).await?;
            not_doomed(&sandbox)?;
            self.halt(&sandbox).await?;
            self.start_within(&mut sandbox, Duration::ZERO).await?;
            Ok(sandbox)
        };
        let sandbox = restarted.await.inspect_err(refused("restart", owner))?;
        info!(sandbox = %sandbox.id.0, "restarted a sandbox");
        Ok(())
    }

    // Its token goes first: a stop that fails part way leaves it running without one.
    pub(super) async fn halt(&self, sandbox: &Sandbox) -> Result<()> {
        self.repo.revoke_token(&sandbox.id).await?;
        self.engine.stop(&sandbox.id).await
    }

    /// What a client adapter of the front door kept for the sandbox, such as what it answers for
    /// the sandbox while it sleeps.
    pub async fn client_state(&self, id: &SandboxId, client: &str) -> Result<Option<String>> {
        self.repo.client_state(id, client).await
    }

    pub async fn keep_client_state(&self, id: &SandboxId, client: &str, state: &str) -> Result<()> {
        self.repo.set_client_state(id, client, state).await
    }

    pub(super) async fn status(&self, sandbox: &Sandbox) -> SandboxStatus {
        self.engine
            .status(&sandbox.id)
            .await
            .unwrap_or_else(|_| SandboxStatus::Failed("engine status unavailable".to_owned()))
    }

    /// Asks for reach within the reach settings, which the sandbox's next start applies.
    pub async fn set_reach(
        &self,
        owner: &User,
        name: &SandboxName,
        request: ReachRequest,
    ) -> Result<SandboxView> {
        let asked = async {
            let sandbox = self.find(owner, name).await?;
            let offer = self.settings.reach().await?;
            offer.check(&request)?;
            if sandbox.reach.as_ref() == Some(&request) {
                return Ok(());
            }
            let max = Some(offer.max_per_member);
            self.repo
                .set_reach(&sandbox.id, Some(&request), Utc::now(), max)
                .await?;
            let ports: Vec<String> = request.ports().iter().map(ToString::to_string).collect();
            info!(sandbox = %sandbox.id.0, ports = %ports.join(","), "set a sandbox's reach");
            Ok(())
        };
        asked.await.inspect_err(refused("set_reach", owner))?;
        self.get(owner, name).await
    }

    /// Removes the sandbox's reach, which its next start takes away.
    pub async fn clear_reach(&self, owner: &User, name: &SandboxName) -> Result<SandboxView> {
        let sandbox = self
            .find(owner, name)
            .await
            .inspect_err(refused("clear_reach", owner))?;
        if sandbox.reach.is_some() {
            self.repo
                .set_reach(&sandbox.id, None, Utc::now(), None)
                .await?;
            info!(sandbox = %sandbox.id.0, "removed a sandbox's reach");
        }
        self.get(owner, name).await
    }

    pub async fn set_default(&self, owner: &User, name: &SandboxName) -> Result<()> {
        let sandbox = self
            .find(owner, name)
            .await
            .inspect_err(refused("set_default", owner))?;
        self.repo.set_default(owner.id, &sandbox.id).await
    }

    pub async fn resolve(&self, owner: &User, name: Option<&SandboxName>) -> Result<Sandbox> {
        if let Some(name) = name {
            return self.find(owner, name).await;
        }
        let sandboxes = self.repo.list(owner.id).await?;
        let default = self.default_among(owner.id, &sandboxes).await?;
        sandboxes
            .into_iter()
            .find(|sandbox| Some(&sandbox.id) == default.as_ref())
            .ok_or_else(|| Error::NotFound(format!("default sandbox of {}", owner.handle)))
    }

    /// Starts the sandbox with its current setup, waiting up to the wake deadline.
    pub async fn start(&self, sandbox: &Sandbox) -> Result<Readiness> {
        let started = self
            .start_within(&mut sandbox.clone(), self.timeouts.wake_deadline)
            .await;
        started.inspect_err(|error| {
            if error.is_refusal() {
                let (sandbox, reason) = (&sandbox.id.0, error.to_string());
                info!(action = %"start", %sandbox, reason, "refused a sandbox action");
            }
        })
    }

    /// Records the start on `sandbox` too, unless the engine kept it running as it was.
    /// Issues the sandbox a token for the start, which it keeps only if the start boots it.
    async fn start_within(&self, sandbox: &mut Sandbox, deadline: Duration) -> Result<Readiness> {
        let began = Instant::now();
        not_doomed(sandbox)?;
        // Taken before the setup loads, so a change made while it starts counts as after it.
        let at = Utc::now();
        let token = SandboxToken::generate()?;
        let boot = self.setup.boot(sandbox, &token).await?;
        let spec = self.spec(sandbox).await?;
        let started = self
            .engine
            .start(&sandbox.id, spec.as_ref(), boot, deadline)
            .await?;
        if started.booted {
            let (reach, connector) = match spec {
                Some(spec) => (spec.reach, spec.connector),
                None => (sandbox.reach_applied.clone(), sandbox.connector_applied),
            };
            self.repo
                .record_start(&sandbox.id, at, &token.hash(), reach.as_ref(), connector)
                .await?;
            sandbox.started_at = Some(at);
            sandbox.reach_applied = reach;
            sandbox.connector_applied = connector;
        }
        let (id, booted, ms) = (&sandbox.id.0, started.booted, began.elapsed().as_millis());
        let ready = started.readiness == Readiness::Ready;
        // Only a start from stopped is news: a connection arrives at a running sandbox this way,
        // and the front door asks again each second while one wakes.
        if booted {
            info!(sandbox = %id, booted, ready, ms, "started a sandbox");
        } else {
            debug!(sandbox = %id, booted, ready, ms, "started a sandbox");
        }
        Ok(started.readiness)
    }

    /// Refuses an image the catalog does not let users name, or one that takes more to
    /// download than it allows.
    pub async fn check_named_image(&self, reference: &str) -> Result<()> {
        let catalog = self.catalog().await?;
        self.named_image(&catalog, reference).await.map(drop)
    }

    async fn named_image(&self, catalog: &Catalog, reference: &str) -> Result<ImageReference> {
        let allowed = catalog.named_images().ok_or_else(|| {
            Error::Invalid("sandboxes run only the catalog's images here".to_owned())
        })?;
        let image = ImageReference::parse(reference)?;
        allowed.check(&image)?;
        let size = self.registry.download_size(&image).await?;
        let max = allowed.max_bytes.get();
        if size > max {
            return Err(Error::Invalid(format!(
                "{image} takes {} to download, more than the {} an image may take here",
                mebibytes(size),
                mebibytes(max)
            )));
        }
        Ok(image)
    }

    async fn spec(&self, sandbox: &Sandbox) -> Result<Option<SandboxSpec>> {
        let owner = self.users.get(sandbox.owner).await?.ok_or_else(|| {
            Error::internal("store", format!("sandbox {} has no owner", sandbox.id.0))
        })?;
        let reach_offered = self.settings.reach().await?.enabled;
        let public = self.settings.public().await?.enabled;
        Ok(spec_of(
            &self.catalog().await?,
            sandbox,
            owner.handle,
            reach_offered,
            public,
        ))
    }

    pub(super) async fn find(&self, owner: &User, name: &SandboxName) -> Result<Sandbox> {
        self.repo
            .by_name(owner.id, name)
            .await?
            .ok_or_else(|| Error::NotFound(format!("sandbox {name}")))
    }

    async fn is_default(&self, sandbox: &Sandbox) -> Result<bool> {
        let theirs = self.repo.list(sandbox.owner).await?;
        let default = self.default_among(sandbox.owner, &theirs).await?;
        Ok(default.as_ref() == Some(&sandbox.id))
    }

    // The owner's pick, or else their oldest sandbox.
    async fn default_among(
        &self,
        owner: UserId,
        oldest_first: &[Sandbox],
    ) -> Result<Option<SandboxId>> {
        let picked = self.repo.default_id(owner).await?;
        Ok(picked.or_else(|| {
            oldest_first
                .iter()
                .find(|sandbox| sandbox.owner == owner)
                .map(|sandbox| sandbox.id.clone())
        }))
    }

    async fn view(&self, sandbox: Sandbox, owner: User, is_default: bool) -> SandboxView {
        let status = self.status(&sandbox).await;
        let running = status == SandboxStatus::Running;
        let changed_since_start = |changed: Option<DateTime<Utc>>| {
            running
                && changed.is_some_and(|changed| {
                    sandbox.started_at.is_none_or(|started| started < changed)
                })
        };
        let stale_setup = changed_since_start(sandbox.setup_changed_at);
        let reached = self.engine.reach(&sandbox.id).await.ok().flatten();
        let reach = (sandbox.reach.is_some() || reached.is_some()).then(|| SandboxReach {
            stale: changed_since_start(sandbox.reach_changed_at)
                && !in_force(sandbox.reach.as_ref(), reached.as_ref()),
            requested: sandbox.reach.clone(),
            reached,
        });
        let needs_connector = running
            && sandbox.started_at.is_some()
            && !sandbox.connector_applied
            && (!sandbox.exposures.ports.is_empty()
                || self
                    .settings
                    .public()
                    .await
                    .is_ok_and(|public| public.enabled));
        SandboxView {
            sandbox,
            owner,
            is_default,
            status,
            stale_setup,
            reach,
            needs_connector,
        }
    }
}

/// Whether the reach in force has the ports asked for, in whatever order the engine reports them.
fn in_force(requested: Option<&ReachRequest>, reached: Option<&Reached>) -> bool {
    let sorted = |ports: &[Port]| {
        let mut ports = ports.to_vec();
        ports.sort_unstable();
        ports
    };
    requested.map(|request| sorted(request.ports()))
        == reached.map(|reached| sorted(&reached.ports))
}

/// What the sandbox is made from now, from the catalog entries it was made from, disabled or not,
/// with its reach while the settings offer reach, and a connector while public reach is on, so
/// that a first exposure needs no restart, or while it still exposes something, so that what it
/// exposes answers until unexposed. None once the catalog no longer has its image or its size.
fn spec_of(
    catalog: &Catalog,
    sandbox: &Sandbox,
    owner: Handle,
    reach_offered: bool,
    public_on: bool,
) -> Option<SandboxSpec> {
    let image = match &sandbox.image {
        SandboxImage::Catalog(key) => catalog.image(Some(key)).ok()?.reference.clone(),
        SandboxImage::Named(reference) => reference.to_string(),
    };
    Some(SandboxSpec {
        owner,
        user: sandbox.owner,
        name: sandbox.name.clone(),
        image,
        resources: catalog.size(Some(&sandbox.size)).ok()?.resources,
        reach: sandbox.reach.clone().filter(|_| reach_offered),
        connector: public_on || !sandbox.exposures.ports.is_empty(),
    })
}

fn offered_image<'a>(catalog: &'a Catalog, key: &ImageKey) -> Result<&'a ImageOption> {
    let image = catalog.image(Some(key))?;
    if !image.enabled {
        return Err(Error::Invalid(format!("image \"{key}\" is not offered")));
    }
    Ok(image)
}

fn offered_size<'a>(catalog: &'a Catalog, key: &SizeKey) -> Result<&'a SizePreset> {
    let size = catalog.size(Some(key))?;
    if !size.enabled {
        return Err(Error::Invalid(format!("size \"{key}\" is not offered")));
    }
    Ok(size)
}

fn mebibytes(bytes: u64) -> String {
    format!("{} MiB", bytes.div_ceil(1 << 20))
}

/// Logs a refusal of `action` for `owner` with its reason. A failure is logged where it is answered.
pub(super) fn refused<'a>(action: &'static str, owner: &'a User) -> impl FnOnce(&Error) + 'a {
    move |error| {
        if error.is_refusal() {
            let reason = error.to_string();
            info!(%action, owner = %owner.handle, reason, "refused a sandbox action");
        }
    }
}

/// A sandbox scheduled for deletion stays stopped until its owner cancels the deletion.
fn not_doomed(sandbox: &Sandbox) -> Result<()> {
    match sandbox.delete_at {
        Some(at) => Err(Error::Conflict(format!(
            "sandbox {} is to be deleted at {}; cancel the deletion to use it again",
            sandbox.name,
            at.to_rfc3339_opts(SecondsFormat::Secs, true)
        ))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use std::num::NonZeroU64;

    use super::{CreateSandbox, SandboxReach, SandboxView, UserDefaults};
    use crate::app::EntryChange;
    use crate::app::{
        Allowance, AllowedPorts, Catalog, CatalogChange, ExposeHow, LimitsChange, NamedImages,
        PublicChange, ReachChange,
    };
    use crate::domain::SandboxName;
    use crate::domain::{Admin, Handle, Port, ReachRequest, Reached};
    use crate::domain::{Entry, Sandbox, SandboxStatus, SizeKey, User};
    use crate::fakes::{EngineCall, Logs};
    use crate::fakes::{
        MAX_SANDBOXES, WAKE_DEADLINE, World, admin_proof, bytes, catalog, catalog_change,
        default_names, defaults, exposed, file, request, sandbox_name, size_preset, unchanged,
        variable,
    };
    use crate::{Error, Result};

    const SANDBOXES: &str = "corral_core::app::sandboxes";

    fn change(entry: &Entry, value: Option<&str>) -> EntryChange {
        EntryChange {
            value: value.map(bytes),
            ..unchanged(entry)
        }
    }
    use crate::ports::{EventKind, Fact, Readiness, SandboxEngine, UserRepo};

    #[tokio::test]
    async fn each_action_and_refusal_is_logged_without_a_members_values() {
        let w = World::new();
        let adam = w.member("adam").await;
        w.entry(&adam, variable("GH_TOKEN"), "the-secret-value", true)
            .await;
        let logs = Logs::capture();
        let main = w.sandbox(&adam, "main").await;
        let refused = w.sandboxes.create(&adam, request("main", None, None)).await;
        assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
        let name = sandbox_name("main");
        w.sandboxes.stop(&adam, &name).await.unwrap();
        w.sandboxes.wake(&adam, &name).await.unwrap();
        w.sandboxes.start(&main).await.unwrap();
        w.sandboxes.restart(&adam, &name).await.unwrap();
        w.sandboxes.delete(&adam, &name).await.unwrap();
        let missing = w.sandboxes.stop(&adam, &name).await;
        assert!(matches!(missing, Err(Error::NotFound(_))), "{missing:?}");

        let untimed: Vec<String> = logs
            .lines()
            .iter()
            .map(|line| {
                let fields = line.split(' ').filter(|field| !field.starts_with("ms="));
                fields.collect::<Vec<_>>().join(" ")
            })
            .collect();
        let started = format!(
            " INFO {SANDBOXES}: started a sandbox sandbox={} booted=true ready=true",
            main.id.0
        );
        let id = &main.id.0;
        assert_eq!(
            untimed,
            [
                format!(
                    "DEBUG corral_core::app::setup: attached a setup entry sandbox={id} \
                     entry=\"variable GH_TOKEN\""
                ),
                format!(
                    " INFO {SANDBOXES}: created a sandbox sandbox={id} owner=adam name=main \
                     image=base size=small"
                ),
                started.clone(),
                format!(
                    " INFO {SANDBOXES}: refused a sandbox action action=create owner=adam \
                     reason=\"conflict: sandbox main already exists\""
                ),
                format!(" INFO {SANDBOXES}: put a sandbox to sleep sandbox={id}"),
                started.clone(),
                format!(
                    "DEBUG {SANDBOXES}: started a sandbox sandbox={id} booted=false ready=true"
                ),
                started,
                format!(" INFO {SANDBOXES}: restarted a sandbox sandbox={id}"),
                format!(" INFO {SANDBOXES}: deleted a sandbox sandbox={id}"),
                format!(
                    " INFO {SANDBOXES}: refused a sandbox action action=stop owner=adam \
                     reason=\"not found: sandbox main\""
                ),
            ]
        );
        assert!(!untimed.join("\n").contains("the-secret-value"));
    }

    #[tokio::test]
    async fn create_provisions_from_the_catalog_then_starts_without_waiting() {
        let w = World::new();
        w.offer_tools().await;
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        for (owner, value) in [(&adam, "adams"), (&eve, "eves")] {
            w.entry(owner, variable("GH_TOKEN"), value, true).await;
        }
        w.engine.set_waking(true);

        let created = w
            .sandboxes
            .create(&adam, request("main", Some("tools"), Some("large")))
            .await
            .unwrap();
        let sandbox = &created.sandbox;
        assert_eq!(
            (
                sandbox.owner,
                sandbox.name.as_str(),
                sandbox.image.to_string().as_str(),
                sandbox.size.as_str()
            ),
            (adam.id, "main", "tools", "large")
        );
        assert_eq!(
            (&created.owner, created.is_default, &created.status),
            (&adam, true, &SandboxStatus::Starting)
        );

        let calls = w.engine.calls();
        let [
            EngineCall::Create { id, spec },
            EngineCall::Start {
                id: started,
                spec: started_from,
                boot,
                deadline,
            },
        ] = calls.as_slice()
        else {
            panic!("{calls:?}");
        };
        assert_eq!((id, started), (&sandbox.id, &sandbox.id));
        assert_eq!(started_from.as_ref(), Some(spec));
        assert_eq!((&spec.owner, &spec.name), (&adam.handle, &sandbox.name));
        assert_eq!(spec.image, "ghcr.io/adamaq01/corral-tools:2");
        assert_eq!(
            spec.resources,
            catalog()
                .size(Some(&SizeKey::parse("large").unwrap()))
                .unwrap()
                .resources
        );
        assert_eq!(exposed(&boot.env), ["GH_TOKEN=adams"]);
        assert_eq!(*deadline, Duration::ZERO);
        assert_eq!(
            w.sandboxes.get(&adam, &sandbox.name).await.unwrap(),
            created
        );
    }

    #[tokio::test]
    async fn create_refuses_duplicates_the_limit_and_unknown_choices_before_the_engine() {
        let w = World::new();
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        for n in 0..MAX_SANDBOXES {
            w.sandbox(&adam, &format!("box-{n}")).await;
        }
        let refusals = [
            (&adam, request("box-0", None, None)),
            (&adam, request("extra", None, None)),
            (&eve, request("main", Some("nope"), None)),
            (&eve, request("main", None, Some("nope"))),
        ];
        let mut errors = Vec::new();
        for (owner, refused) in refusals {
            errors.push(w.sandboxes.create(owner, refused).await.unwrap_err());
        }
        assert!(
            matches!(
                errors.as_slice(),
                [
                    Error::Conflict(_),
                    Error::LimitReached(_),
                    Error::Invalid(_),
                    Error::Invalid(_)
                ]
            ),
            "{errors:?}"
        );
        w.sandbox(&eve, "main").await;

        let creates = w
            .engine
            .calls()
            .iter()
            .filter(|call| matches!(call, EngineCall::Create { .. }))
            .count();
        assert_eq!(creates, MAX_SANDBOXES + 1);
    }

    #[tokio::test]
    async fn a_failed_engine_create_leaves_nothing_behind() {
        let w = World::new();
        let adam = w.member("adam").await;
        w.engine.fail_creates();
        assert!(matches!(
            w.sandboxes.create(&adam, request("main", None, None)).await,
            Err(Error::Internal { .. })
        ));
        assert_eq!(w.sandboxes.list(&adam).await.unwrap(), []);
        let calls = w.engine.calls();
        assert!(
            matches!(
                calls.as_slice(),
                [EngineCall::Create { id, .. }, EngineCall::Delete(deleted)] if id == deleted
            ),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn the_default_is_the_owners_pick_or_else_their_oldest() {
        let w = World::new();
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        let main = w.sandbox(&adam, "main").await;
        let dev = w.sandbox(&adam, "dev").await;
        let tools = w.sandbox(&adam, "tools").await;
        let defaults = async || {
            let listed: Vec<String> = default_names(&w.sandboxes.list(&adam).await.unwrap())
                .into_iter()
                .map(str::to_owned)
                .collect();
            let resolved = w.sandboxes.resolve(&adam, None).await.unwrap();
            assert_eq!(listed, [resolved.name.to_string()]);
            resolved
        };
        assert_eq!(defaults().await, main);

        w.sandboxes.set_default(&adam, &dev.name).await.unwrap();
        assert_eq!(defaults().await, dev);
        assert!(w.sandboxes.get(&adam, &dev.name).await.unwrap().is_default);
        assert!(!w.sandboxes.get(&adam, &main.name).await.unwrap().is_default);

        w.sandboxes.delete(&adam, &dev.name).await.unwrap();
        assert_eq!(defaults().await, main);
        w.sandboxes.delete(&adam, &main.name).await.unwrap();
        assert_eq!(defaults().await, tools);

        assert!(matches!(
            w.sandboxes.resolve(&eve, None).await,
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            w.sandboxes.resolve(&eve, Some(&tools.name)).await,
            Err(Error::NotFound(_))
        ));
        for missing in [&tools.name, &sandbox_name("missing")] {
            assert!(matches!(
                w.sandboxes.set_default(&eve, missing).await,
                Err(Error::NotFound(_))
            ));
        }
        assert_eq!(
            w.sandboxes.resolve(&adam, Some(&tools.name)).await.unwrap(),
            tools
        );
    }

    #[tokio::test]
    async fn delete_removes_the_sandbox_from_the_engine_and_the_list() {
        let w = World::new();
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        w.sandboxes.delete(&adam, &main.name).await.unwrap();
        assert!(matches!(
            w.engine.status(&main.id).await,
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            w.sandboxes.get(&adam, &main.name).await,
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            w.sandboxes.delete(&adam, &main.name).await,
            Err(Error::NotFound(_))
        ));
        w.sandbox(&adam, "main").await;
    }

    #[tokio::test]
    async fn wake_applies_fresh_env_only_from_stopped_and_restart_applies_it_always() {
        let w = World::new();
        let adam = w.member("adam").await;
        let gh = w
            .entry(&adam, variable("GH_TOKEN"), "at-create", true)
            .await;
        let main = w.sandbox(&adam, "main").await;
        let set = async |value: &str| {
            w.setup
                .change(&adam, gh.id, change(&gh, Some(value)))
                .await
                .unwrap();
        };
        let env = || exposed(&w.engine.env_of(&main.id).unwrap());
        w.sandboxes.stop(&adam, &main.name).await.unwrap();

        set("after-create").await;
        assert_eq!(
            w.sandboxes.wake(&adam, &main.name).await.unwrap(),
            Readiness::Ready
        );
        assert_eq!(env(), ["GH_TOKEN=after-create"]);
        assert!(matches!(
            w.engine.calls().last(),
            Some(EngineCall::Start { deadline, .. }) if *deadline == WAKE_DEADLINE
        ));

        set("rotated").await;
        w.sandboxes.wake(&adam, &main.name).await.unwrap();
        assert_eq!(env(), ["GH_TOKEN=after-create"]);
        w.sandboxes.restart(&adam, &main.name).await.unwrap();
        assert_eq!(env(), ["GH_TOKEN=rotated"]);
        let calls = w.engine.calls();
        assert!(
            matches!(
                &calls[calls.len() - 2..],
                [EngineCall::Stop(_), EngineCall::Start { deadline, .. }]
                    if *deadline == Duration::ZERO
            ),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn a_start_makes_the_sandbox_from_its_catalog_entries_as_they_are_now() {
        let w = World::new();
        let adam = w.member("adam").await;
        w.offer_tools().await;
        let main = w
            .sandboxes
            .create(&adam, request("main", Some("tools"), Some("large")))
            .await
            .unwrap()
            .sandbox;
        let started_from = || match w.engine.calls().last() {
            Some(EngineCall::Start { spec, .. }) => spec.clone(),
            other => panic!("{other:?}"),
        };
        let now = w.sandboxes.catalog().await.unwrap();
        let save = async |images, sizes| {
            let catalog = Catalog::new(images, sizes, now.defaults().clone()).unwrap();
            w.sandboxes_with(catalog).await;
        };
        let (mut images, mut sizes) = (now.images().to_vec(), now.sizes().to_vec());
        images[1].reference = "ghcr.io/adamaq01/corral-tools:3".to_owned();
        sizes[1].resources = sizes[0].resources;
        save(images.clone(), sizes.clone()).await;
        w.sandboxes.stop(&adam, &main.name).await.unwrap();

        w.sandboxes.wake(&adam, &main.name).await.unwrap();
        let spec = started_from().unwrap();
        assert_eq!(
            (spec.image.as_str(), spec.resources),
            ("ghcr.io/adamaq01/corral-tools:3", sizes[0].resources)
        );
        assert_eq!((&spec.owner, &spec.name), (&adam.handle, &main.name));

        for (images, sizes) in [
            (images[..1].to_vec(), sizes.clone()),
            (images.clone(), sizes[..1].to_vec()),
        ] {
            w.sandboxes.stop(&adam, &main.name).await.unwrap();
            save(images, sizes).await;
            assert!(matches!(
                w.sandboxes.wake(&adam, &main.name).await.unwrap(),
                Readiness::Ready
            ));
            assert_eq!(started_from(), None, "it runs as it was last made");
        }
    }

    #[tokio::test]
    async fn an_image_its_owner_names_runs_when_the_catalog_allows_its_registry_and_size() {
        let w = World::new();
        let adam = w.member("adam").await;
        let named = |name: &str, reference: &str| CreateSandbox {
            image_reference: Some(reference.to_owned()),
            ..request(name, None, Some("large"))
        };
        w.registry.publish("ghcr.io/acme/tools:1", 100 << 20);
        w.registry.publish("ghcr.io/acme/huge:1", 600 << 20);
        w.registry.publish("debian:13", 50 << 20);
        let refused = async |request| refusal(w.sandboxes.create(&adam, request).await);

        assert!(
            refused(named("tools", "ghcr.io/acme/tools:1"))
                .await
                .contains("only the catalog's images")
        );
        w.sandboxes_with(catalog().with_named_images(NamedImages {
            registries: vec!["ghcr.io/acme".to_owned()],
            max_bytes: NonZeroU64::new(500 << 20).unwrap(),
        }))
        .await;
        let created = w
            .sandboxes
            .create(&adam, named("tools", "ghcr.io/acme/tools:1"))
            .await
            .unwrap();
        assert_eq!(created.sandbox.image.to_string(), "ghcr.io/acme/tools:1");
        let Some(EngineCall::Create { spec, .. }) = w
            .engine
            .calls()
            .into_iter()
            .find(|call| matches!(call, EngineCall::Create { .. }))
        else {
            panic!("no create");
        };
        assert_eq!(spec.image, "ghcr.io/acme/tools:1");
        assert_eq!(
            spec.resources,
            catalog()
                .size(Some(&SizeKey::parse("large").unwrap()))
                .unwrap()
                .resources
        );

        for (request, expected) in [
            (named("a", "debian:13"), "none of the registries"),
            (
                named("b", "ghcr.io/acme/huge:1"),
                "takes 600 MiB to download, more than the 500 MiB",
            ),
            (named("c", "ghcr.io/acme/missing:1"), "no image"),
            (named("d", "Not An Image"), "not an image reference"),
            (
                CreateSandbox {
                    image: Some(crate::domain::ImageKey::parse("base").unwrap()),
                    ..named("e", "ghcr.io/acme/tools:1")
                },
                "not both",
            ),
        ] {
            let message = refused(request).await;
            assert!(message.contains(expected), "{message}");
        }
        assert_eq!(
            w.registry.reads(),
            [
                "ghcr.io/acme/tools:1",
                "ghcr.io/acme/huge:1",
                "ghcr.io/acme/missing:1"
            ],
            "only images from an allowed registry are read"
        );
        assert_eq!(
            w.sandboxes.list(&adam).await.unwrap().len(),
            1,
            "nothing is made of a refused image"
        );
    }

    /// The sandboxes that run without their latest setup change, as admins and their owner
    /// see them.
    async fn stale_ones(w: &World, root: &User, adam: &User) -> Vec<String> {
        let stale = |views: Vec<SandboxView>| -> Vec<String> {
            let mut names: Vec<String> = views
                .into_iter()
                .filter(|view| view.stale_setup)
                .map(|view| format!("{}.{}", view.sandbox.name, view.owner.handle))
                .collect();
            names.sort();
            names
        };
        let seen = stale(w.sandboxes.list_all(&admin_proof(root)).await.unwrap());
        let adams = stale(w.sandboxes.list(adam).await.unwrap());
        assert!(adams.iter().all(|name| seen.contains(name)), "{adams:?}");
        seen
    }

    #[tokio::test]
    async fn a_setup_change_leaves_running_sandboxes_stale_until_they_start_again() {
        let w = World::new();
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        let root = w.admin("root").await;
        let gh = w.entry(&adam, variable("GH_TOKEN"), "zero", true).await;
        let main = w.sandbox(&adam, "main").await;
        let dev = w.sandbox(&adam, "dev").await;
        w.entry(&eve, variable("GH_TOKEN"), "eves", true).await;
        w.sandbox(&eve, "main").await;
        let later = w.entry(&adam, file("notes"), "n", false).await;
        w.sandboxes.stop(&adam, &dev.name).await.unwrap();
        let stale = async || stale_ones(&w, &root, &adam).await;
        let fresh = async || {
            w.sandboxes.restart(&adam, &main.name).await.unwrap();
            assert_eq!(stale().await, [] as [&str; 0]);
        };
        assert_eq!(stale().await, [] as [&str; 0]);

        w.setup
            .change(&adam, gh.id, change(&gh, Some("one")))
            .await
            .unwrap();
        assert_eq!(stale().await, ["main.adam"]);
        w.sandboxes.wake(&adam, &main.name).await.unwrap();
        w.access.arrive("main.adam").await.unwrap();
        assert_eq!(stale().await, ["main.adam"]);
        fresh().await;

        w.setup
            .change(
                &adam,
                gh.id,
                EntryChange {
                    apply_to_new: false,
                    ..change(&gh, None)
                },
            )
            .await
            .unwrap();
        assert_eq!(
            stale().await,
            [] as [&str; 0],
            "the flag reaches no sandbox"
        );

        w.setup.attach(&adam, &main.name, later.id).await.unwrap();
        assert_eq!(stale().await, ["main.adam"]);
        fresh().await;
        w.setup
            .set_override(&adam, &main.name, later.id, Some(bytes("main's")))
            .await
            .unwrap();
        assert_eq!(stale().await, ["main.adam"]);
        fresh().await;
        w.setup
            .change(&adam, later.id, change(&later, Some("everyone's")))
            .await
            .unwrap();
        assert_eq!(stale().await, [] as [&str; 0], "main keeps its override");
        w.setup
            .set_override(&adam, &main.name, later.id, None)
            .await
            .unwrap();
        assert_eq!(stale().await, ["main.adam"]);
        fresh().await;
        w.setup.detach(&adam, &main.name, later.id).await.unwrap();
        assert_eq!(stale().await, ["main.adam"]);
        fresh().await;

        w.setup.delete(&adam, gh.id).await.unwrap();
        assert_eq!(stale().await, ["main.adam"]);
        w.sandboxes.stop(&adam, &main.name).await.unwrap();
        w.access.arrive("main.adam").await.unwrap();
        w.sandboxes.wake(&adam, &dev.name).await.unwrap();
        assert_eq!(stale().await, [] as [&str; 0]);
        assert_eq!(
            exposed(&w.engine.env_of(&main.id).unwrap()),
            [] as [&str; 0]
        );
    }

    #[tokio::test]
    async fn list_and_get_report_engine_status() {
        let w = World::new();
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        let dev = w.sandbox(&adam, "dev").await;
        w.sandboxes.stop(&adam, &dev.name).await.unwrap();
        assert_eq!(
            w.sandboxes.list(&adam).await.unwrap(),
            [
                SandboxView {
                    sandbox: main,
                    owner: adam.clone(),
                    is_default: true,
                    status: SandboxStatus::Running,
                    stale_setup: false,
                    reach: None,
                    needs_connector: false,
                },
                SandboxView {
                    sandbox: dev.clone(),
                    owner: adam.clone(),
                    is_default: false,
                    status: SandboxStatus::Sleeping,
                    stale_setup: false,
                    reach: None,
                    needs_connector: false,
                },
            ]
        );
        assert_eq!(
            w.sandboxes.get(&adam, &dev.name).await.unwrap().status,
            SandboxStatus::Sleeping
        );
    }

    #[tokio::test]
    async fn engine_errors_stay_out_of_the_view() {
        let w = World::new();
        let adam = w.member("adam").await;
        let root = w.admin("root").await;
        let main = w.sandbox(&adam, "main").await;
        w.sandbox(&adam, "dev").await;
        w.engine.delete(&main.id).await.unwrap();
        let engine_error = w.engine.status(&main.id).await.unwrap_err().to_string();
        assert!(engine_error.contains(&main.id.0), "{engine_error}");

        let unavailable = SandboxStatus::Failed("engine status unavailable".to_owned());
        let views = [
            vec![w.sandboxes.get(&adam, &main.name).await.unwrap()],
            w.sandboxes.list(&adam).await.unwrap(),
            w.sandboxes.list_all(&admin_proof(&root)).await.unwrap(),
        ];
        for view in views
            .iter()
            .flatten()
            .filter(|view| view.sandbox.id == main.id)
        {
            assert_eq!(view.status, unavailable);
        }
        assert_eq!(views.iter().flatten().count(), 5);
    }

    #[tokio::test]
    async fn list_all_names_each_owner() {
        let w = World::new();
        let adam = w.member("adam").await;
        let root = w.admin("root").await;
        let adams = w.sandbox(&adam, "main").await;
        let spare = w.sandbox(&adam, "spare").await;
        let roots = w.sandbox(&root, "main").await;
        w.sandboxes.set_default(&adam, &spare.name).await.unwrap();
        let all: Vec<(Sandbox, String, bool)> = w
            .sandboxes
            .list_all(&admin_proof(&root))
            .await
            .unwrap()
            .into_iter()
            .map(|view| (view.sandbox, view.owner.handle.to_string(), view.is_default))
            .collect();
        assert_eq!(
            all,
            [
                (adams, "adam".to_owned(), false),
                (spare, "adam".to_owned(), true),
                (roots, "root".to_owned(), true)
            ]
        );
    }

    #[tokio::test]
    async fn create_takes_the_owners_defaults_for_what_it_leaves_out() {
        let w = World::new();
        w.offer_tools().await;
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        w.sandboxes
            .set_defaults(&adam, &defaults("tools", "large"))
            .await
            .unwrap();
        let made = async |owner, name, image, size| {
            let view = w
                .sandboxes
                .create(owner, request(name, image, size))
                .await
                .unwrap();
            format!("{} {}", view.sandbox.image, view.sandbox.size)
        };
        assert_eq!(made(&adam, "a", None, None).await, "tools large");
        assert_eq!(made(&adam, "b", Some("base"), None).await, "base large");
        assert_eq!(made(&adam, "c", None, Some("small")).await, "tools small");
        assert_eq!(made(&eve, "a", None, None).await, "base small");
    }

    #[tokio::test]
    async fn defaults_are_the_catalogs_first_until_picked_and_once_no_longer_offered() {
        let w = World::new();
        w.offer_tools().await;
        let adam = w.member("adam").await;
        let effective = async || w.sandboxes.defaults(&adam).await.unwrap();
        assert_eq!(
            effective().await,
            UserDefaults {
                defaults: defaults("base", "small"),
                withdrawn: false
            }
        );
        for unknown in [defaults("gone", "large"), defaults("tools", "gone")] {
            assert!(matches!(
                w.sandboxes.set_defaults(&adam, &unknown).await,
                Err(Error::Invalid(_))
            ));
        }
        assert_eq!(effective().await.defaults, defaults("base", "small"));
        w.sandboxes
            .set_defaults(&adam, &defaults("tools", "large"))
            .await
            .unwrap();
        assert_eq!(
            effective().await,
            UserDefaults {
                defaults: defaults("tools", "large"),
                withdrawn: false
            }
        );
        w.users
            .set_sandbox_defaults(adam.id, &defaults("retired", "large"))
            .await
            .unwrap();
        assert_eq!(
            effective().await,
            UserDefaults {
                defaults: defaults("base", "large"),
                withdrawn: true
            }
        );
    }

    #[tokio::test]
    async fn admins_inspect_any_sandbox_with_its_view_and_what_its_engine_reports() {
        let w = World::new();
        let adam = w.member("adam").await;
        let admin = admin_proof(&w.admin("root").await);
        let main = w.sandbox(&adam, "main").await;
        w.sandbox(&adam, "dev").await;
        w.engine
            .record_event(&main.id, EventKind::Normal, "Scheduled", "on node-1");
        w.engine
            .record_event(&main.id, EventKind::Warning, "BackOff", "restarting");
        let inspect = async || {
            w.sandboxes
                .inspect(&admin, &adam.handle, &main.name)
                .await
                .unwrap()
        };

        let running = inspect().await;
        assert_eq!(
            running.view,
            w.sandboxes.get(&adam, &main.name).await.unwrap()
        );
        assert_eq!(
            running.inspection.facts,
            [
                Fact::new("Sandbox", main.id.0.clone()),
                Fact::new("Pod", main.id.0.clone())
            ]
        );
        let events: Vec<(EventKind, &str)> = running
            .inspection
            .events
            .iter()
            .map(|event| (event.kind, event.reason.as_str()))
            .collect();
        assert_eq!(
            events,
            [
                (EventKind::Warning, "BackOff"),
                (EventKind::Normal, "Scheduled")
            ]
        );

        w.sandboxes.stop(&adam, &main.name).await.unwrap();
        let asleep = inspect().await;
        assert_eq!(asleep.view.status, SandboxStatus::Sleeping);
        assert_eq!(asleep.inspection.facts[1], Fact::new("Pod", None));

        w.engine.delete(&main.id).await.unwrap();
        let gone = inspect().await;
        assert_eq!(
            gone.view.status,
            SandboxStatus::Failed("engine status unavailable".to_owned())
        );
        assert_eq!(
            gone.inspection.facts,
            [Fact::new("Sandbox", None), Fact::new("Pod", None)]
        );
    }

    #[tokio::test]
    async fn inspecting_a_sandbox_its_owner_does_not_have_is_not_found() {
        let w = World::new();
        let adam = w.member("adam").await;
        let root = w.admin("root").await;
        let main = w.sandbox(&root, "main").await;
        let admin = admin_proof(&root);
        let nobody = Handle::parse("nobody").unwrap();
        for (owner, name) in [
            (&adam.handle, &main.name),
            (&nobody, &main.name),
            (&root.handle, &sandbox_name("missing")),
        ] {
            assert!(matches!(
                w.sandboxes.inspect(&admin, owner, name).await,
                Err(Error::NotFound(_))
            ));
        }
    }

    fn large() -> crate::domain::Resources {
        catalog()
            .size(Some(&SizeKey::parse("large").unwrap()))
            .unwrap()
            .resources
    }

    fn disabling(size: &str) -> CatalogChange {
        let mut change = catalog_change(&catalog());
        for preset in &mut change.sizes {
            preset.enabled &= preset.key.as_str() != size;
        }
        change
    }

    fn refusal<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_catalog_change_applies_to_the_next_creation_without_a_restart() {
        let w = World::new();
        let adam = w.member("adam").await;
        let root = admin_proof(&w.admin("root").await);
        let big = || request("big", None, Some("huge"));
        assert_eq!(
            refusal(w.sandboxes.create(&adam, big()).await),
            "unknown size \"huge\""
        );
        let huge = size_preset("huge", 16000, 64);
        let mut change = catalog_change(&catalog());
        change.sizes.push(huge.clone());
        w.settings.set_catalog(&root, change).await.unwrap();

        let made = w.sandboxes.create(&adam, big()).await.unwrap();
        assert_eq!(made.sandbox.size.as_str(), "huge");
        let calls = w.engine.calls();
        let Some(EngineCall::Create { spec, .. }) = calls
            .iter()
            .find(|call| matches!(call, EngineCall::Create { .. }))
        else {
            panic!("{calls:?}");
        };
        assert_eq!(spec.resources, huge.resources);
    }

    #[tokio::test]
    async fn the_limit_applies_to_new_sandboxes_only_and_an_allowance_overrides_it() {
        let w = World::new();
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        let root = admin_proof(&w.admin("root").await);
        for n in 0..MAX_SANDBOXES {
            w.sandbox(&adam, &format!("box-{n}")).await;
        }
        let lowered = LimitsChange {
            max_sandboxes_per_member: Some(2),
            max_running: None,
        };
        w.settings.set_limits(&root, lowered).await.unwrap();

        let refused = w
            .sandboxes
            .create(&adam, request("extra", None, None))
            .await;
        assert!(
            matches!(&refused, Err(Error::LimitReached(message)) if message.contains('2')),
            "{refused:?}"
        );
        assert_eq!(w.sandboxes.list(&adam).await.unwrap().len(), MAX_SANDBOXES);

        let allowance = Allowance {
            max_sandboxes: MAX_SANDBOXES + 1,
        };
        w.settings
            .set_allowance(&root, adam.id, Some(allowance))
            .await
            .unwrap();
        assert_eq!(
            (
                w.sandboxes.max_sandboxes_for(&adam).await.unwrap(),
                w.sandboxes.max_sandboxes_for(&eve).await.unwrap()
            ),
            (MAX_SANDBOXES + 1, 2)
        );
        w.sandboxes
            .create(&adam, request("extra", None, None))
            .await
            .unwrap();
        assert!(matches!(
            w.sandboxes.create(&adam, request("more", None, None)).await,
            Err(Error::LimitReached(_))
        ));
    }

    #[tokio::test]
    async fn a_sandbox_made_from_a_disabled_size_still_starts() {
        let w = World::new();
        let adam = w.member("adam").await;
        let root = admin_proof(&w.admin("root").await);
        let main = w
            .sandboxes
            .create(&adam, request("main", None, Some("large")))
            .await
            .unwrap()
            .sandbox;
        w.sandboxes.stop(&adam, &main.name).await.unwrap();
        w.settings
            .set_catalog(&root, disabling("large"))
            .await
            .unwrap();

        assert_eq!(
            w.sandboxes.wake(&adam, &main.name).await.unwrap(),
            Readiness::Ready
        );
        let calls = w.engine.calls();
        let Some(EngineCall::Start { spec, .. }) = calls.last() else {
            panic!("{calls:?}");
        };
        assert_eq!(spec.as_ref().map(|spec| spec.resources), Some(large()));
    }

    #[tokio::test]
    async fn a_disabled_entry_cannot_be_picked_or_saved_as_a_default() {
        let w = World::new();
        let adam = w.member("adam").await;
        let root = admin_proof(&w.admin("root").await);
        assert_eq!(
            refusal(
                w.sandboxes
                    .create(&adam, request("x", Some("tools"), None))
                    .await
            ),
            "image \"tools\" is not offered"
        );
        assert_eq!(
            refusal(
                w.sandboxes
                    .set_defaults(&adam, &defaults("tools", "small"))
                    .await
            ),
            "image \"tools\" is not offered"
        );

        w.sandboxes
            .set_defaults(&adam, &defaults("base", "large"))
            .await
            .unwrap();
        w.settings
            .set_catalog(&root, disabling("large"))
            .await
            .unwrap();
        assert_eq!(
            w.sandboxes.defaults(&adam).await.unwrap(),
            UserDefaults {
                defaults: defaults("base", "small"),
                withdrawn: true
            }
        );
        assert_eq!(
            refusal(
                w.sandboxes
                    .create(&adam, request("y", None, Some("large")))
                    .await
            ),
            "size \"large\" is not offered"
        );
        assert_eq!(w.sandboxes.list(&adam).await.unwrap(), []);
    }

    #[tokio::test]
    async fn an_admin_finds_an_owner_by_handle_and_a_missing_handle_is_not_found() {
        let w = World::new();
        let adam = w.member("adam").await;
        let root = admin_proof(&w.admin("root").await);
        assert_eq!(w.sandboxes.owner(&root, &adam.handle).await.unwrap(), adam);
        assert!(matches!(
            w.sandboxes
                .owner(&root, &Handle::parse("nobody").unwrap())
                .await,
            Err(Error::NotFound(_))
        ));
    }

    fn ports(texts: &[&str]) -> Vec<Port> {
        texts
            .iter()
            .map(|text| Port::parse(text).unwrap())
            .collect()
    }

    fn reach(texts: &[&str]) -> ReachRequest {
        ReachRequest::new(ports(texts)).unwrap()
    }

    fn at(address: &str, texts: &[&str]) -> Reached {
        Reached {
            address: Some(address.parse().unwrap()),
            ports: ports(texts),
        }
    }

    fn past_allowance<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::LimitReached(message)) => message,
            other => panic!("{other:?}"),
        }
    }

    async fn offer_reach(w: &World, root: &Admin, change: ReachChange) {
        w.settings.set_reach(root, change).await.unwrap();
    }

    fn offering(ports: AllowedPorts) -> ReachChange {
        ReachChange {
            enabled: Some(true),
            max_per_member: None,
            ports: Some(ports),
        }
    }

    #[tokio::test]
    async fn a_reach_is_asked_for_within_the_settings_and_applied_at_the_next_start() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        let dev = w.sandbox(&adam, "dev").await;
        let ask = async |name: &SandboxName, texts: &[&str]| {
            w.sandboxes.set_reach(&adam, name, reach(texts)).await
        };
        let reach_of = async |name: &SandboxName| w.sandboxes.get(&adam, name).await.unwrap().reach;

        assert_eq!(
            refusal(ask(&main.name, &["8080/tcp"]).await),
            "this Corral does not offer reach"
        );
        offer_reach(
            &w,
            &root,
            offering(AllowedPorts::Only(ports(&["8080/tcp", "3000/tcp"]))),
        )
        .await;
        assert_eq!(
            refusal(ask(&main.name, &["8080/tcp", "9000/udp"]).await),
            "port 9000/udp is not offered; the admin allows 8080/tcp, 3000/tcp"
        );
        assert_eq!(reach_of(&main.name).await, None);

        let asked = ask(&main.name, &["8080/tcp", "3000/tcp"]).await.unwrap();
        assert_eq!(
            asked.reach,
            Some(SandboxReach {
                requested: Some(reach(&["8080/tcp", "3000/tcp"])),
                reached: None,
                stale: true,
            })
        );
        assert_eq!(
            past_allowance(ask(&dev.name, &["3000/tcp"]).await),
            "you already have 1 sandbox with reach, the most this Corral allows"
        );
        assert_eq!(reach_of(&dev.name).await, None);
        let changed = ask(&main.name, &["8080/tcp"]).await.unwrap();
        assert_eq!(changed.reach.unwrap().requested, Some(reach(&["8080/tcp"])));

        w.sandboxes.restart(&adam, &main.name).await.unwrap();
        let applied = Some(SandboxReach {
            requested: Some(reach(&["8080/tcp"])),
            reached: Some(at("10.0.0.1", &["8080/tcp"])),
            stale: false,
        });
        assert_eq!(reach_of(&main.name).await, applied);
        let again = ask(&main.name, &["8080/tcp"]).await.unwrap();
        assert_eq!(
            again.reach, applied,
            "asking for the same ports changes nothing"
        );

        w.sandboxes.stop(&adam, &main.name).await.unwrap();
        assert_eq!(
            reach_of(&main.name).await,
            applied,
            "asleep, it keeps its address"
        );
        let cleared = w.sandboxes.clear_reach(&adam, &main.name).await.unwrap();
        assert_eq!(
            cleared.reach,
            Some(SandboxReach {
                requested: None,
                reached: Some(at("10.0.0.1", &["8080/tcp"])),
                stale: false,
            }),
            "asleep, its address goes at its next start"
        );
        w.sandboxes.wake(&adam, &main.name).await.unwrap();
        assert_eq!(w.engine.reach(&main.id).await.unwrap(), None);
        assert_eq!(reach_of(&main.name).await, None);

        ask(&dev.name, &["3000/tcp"]).await.unwrap();
        w.engine.set_reach_pending();
        w.sandboxes.restart(&adam, &dev.name).await.unwrap();
        assert_eq!(
            reach_of(&dev.name).await,
            Some(SandboxReach {
                requested: Some(reach(&["3000/tcp"])),
                reached: Some(Reached {
                    address: None,
                    ports: ports(&["3000/tcp"]),
                }),
                stale: false,
            })
        );
    }

    #[tokio::test]
    async fn removing_reach_from_a_running_sandbox_is_stale_until_its_restart() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        offer_reach(&w, &root, offering(AllowedPorts::Any)).await;
        let ask = async || {
            w.sandboxes
                .set_reach(&adam, &main.name, reach(&["8080/tcp"]))
                .await
                .unwrap()
        };
        ask().await;
        w.sandboxes.restart(&adam, &main.name).await.unwrap();
        let in_force = Some(at("10.0.0.1", &["8080/tcp"]));
        let applied = Some(SandboxReach {
            requested: Some(reach(&["8080/tcp"])),
            reached: in_force.clone(),
            stale: false,
        });
        let removed = Some(SandboxReach {
            requested: None,
            reached: in_force.clone(),
            stale: true,
        });

        let cleared = w.sandboxes.clear_reach(&adam, &main.name).await.unwrap();
        assert_eq!(cleared.reach, removed, "its ports answer until a restart");
        assert_eq!(
            w.sandboxes.list(&adam).await.unwrap()[0].reach,
            removed,
            "the list says the same"
        );
        assert_eq!(
            ask().await.reach,
            applied,
            "asking again for the ports in force leaves nothing to apply"
        );

        w.sandboxes.clear_reach(&adam, &main.name).await.unwrap();
        w.sandboxes.restart(&adam, &main.name).await.unwrap();
        assert_eq!(w.engine.reach(&main.id).await.unwrap(), None);
        assert_eq!(
            w.sandboxes.get(&adam, &main.name).await.unwrap().reach,
            None
        );
    }

    #[tokio::test]
    async fn removing_reach_frees_the_allowance_only_at_the_next_start() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let adam = w.member("adam").await;
        let a = w.sandbox(&adam, "a").await;
        let b = w.sandbox(&adam, "b").await;
        let one_each = ReachChange {
            max_per_member: Some(1),
            ..offering(AllowedPorts::Any)
        };
        offer_reach(&w, &root, one_each).await;
        let ask = async |name: &SandboxName, texts: &[&str]| {
            w.sandboxes.set_reach(&adam, name, reach(texts)).await
        };
        let in_force = async |sandbox: &Sandbox| w.engine.reach(&sandbox.id).await.unwrap();

        ask(&a.name, &["8080/tcp"]).await.unwrap();
        w.sandboxes.restart(&adam, &a.name).await.unwrap();
        w.sandboxes.clear_reach(&adam, &a.name).await.unwrap();
        assert_eq!(in_force(&a).await, Some(at("10.0.0.1", &["8080/tcp"])));
        assert_eq!(
            past_allowance(ask(&b.name, &["3000/tcp"]).await),
            "you already have 1 sandbox with reach, the most this Corral allows",
            "its address holds until its next start"
        );

        w.sandboxes.stop(&adam, &a.name).await.unwrap();
        let stopped = w.sandboxes.resolve(&adam, Some(&a.name)).await.unwrap();
        w.sandboxes.start(&stopped).await.unwrap();
        assert_eq!(in_force(&a).await, None);
        ask(&b.name, &["3000/tcp"]).await.unwrap();
        w.sandboxes.restart(&adam, &b.name).await.unwrap();
        assert_eq!(in_force(&b).await, Some(at("10.0.0.2", &["3000/tcp"])));
    }

    /// Whether the engine's last call, a start, runs a connector beside the sandbox.
    fn started_a_connector(w: &World) -> bool {
        match w.engine.calls().last() {
            Some(EngineCall::Start {
                spec: Some(spec), ..
            }) => spec.connector,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn every_sandbox_of_a_corral_with_public_reach_on_starts_with_a_connector() {
        let w = World::tunnelled();
        let root = admin_proof(&w.admin("root").await);
        let adam = w.member("adam").await;
        let earlier = w.sandbox(&adam, "earlier").await;
        let public = PublicChange {
            enabled: Some(true),
            ..PublicChange::default()
        };
        w.settings.set_public(&root, public).await.unwrap();

        let main = w.sandbox(&adam, "main").await;
        assert!(
            started_a_connector(&w),
            "its first start, with nothing exposed"
        );
        let created = w.engine.calls().into_iter().find_map(|call| match call {
            EngineCall::Create { id, spec } if id == main.id => Some(spec.connector),
            _ => None,
        });
        assert_eq!(created, Some(true));
        w.sandboxes.restart(&adam, &earlier.name).await.unwrap();
        assert!(
            started_a_connector(&w),
            "one made before public reach was on, at its next start"
        );
    }

    #[tokio::test]
    async fn no_sandbox_starts_with_a_connector_while_public_reach_is_off() {
        let w = World::tunnelled();
        let adam = w.member("adam").await;
        w.sandbox(&adam, "main").await;
        assert!(!started_a_connector(&w));
    }

    #[tokio::test]
    async fn what_a_sandbox_still_exposes_keeps_its_connector_after_public_reach_is_off() {
        let w = World::tunnelled();
        let root = admin_proof(&w.admin("root").await);
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        let public = |enabled| PublicChange {
            enabled: Some(enabled),
            ..PublicChange::default()
        };
        let database = Port::parse("5432/tcp").unwrap();
        w.settings.set_public(&root, public(true)).await.unwrap();
        w.sandboxes
            .expose(&adam, &main.name, database, ExposeHow::Private)
            .await
            .unwrap();
        w.settings.set_public(&root, public(false)).await.unwrap();
        let needs_connector = async || {
            let view = w.sandboxes.get(&adam, &main.name).await.unwrap();
            view.needs_connector
        };
        assert!(
            needs_connector().await,
            "started before public reach was on, it still exposes a port"
        );

        w.sandboxes.restart(&adam, &main.name).await.unwrap();
        assert!(
            started_a_connector(&w),
            "what it still exposes keeps answering"
        );
        assert!(!needs_connector().await);

        w.sandboxes
            .unexpose(&adam, &main.name, database)
            .await
            .unwrap();
        w.sandboxes.restart(&adam, &main.name).await.unwrap();
        assert!(!started_a_connector(&w), "once it exposes nothing");
    }

    #[tokio::test]
    async fn the_admin_turning_reach_off_leaves_existing_reach_until_the_next_start() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        let main = w.sandbox(&adam, "main").await;
        let eves = w.sandbox(&eve, "main").await;
        offer_reach(&w, &root, offering(AllowedPorts::Any)).await;
        w.sandboxes
            .set_reach(&adam, &main.name, reach(&["8080/tcp"]))
            .await
            .unwrap();
        w.sandboxes.restart(&adam, &main.name).await.unwrap();
        let applied = Some(SandboxReach {
            requested: Some(reach(&["8080/tcp"])),
            reached: Some(at("10.0.0.1", &["8080/tcp"])),
            stale: false,
        });

        let off = ReachChange {
            enabled: Some(false),
            ..ReachChange::default()
        };
        offer_reach(&w, &root, off).await;
        assert_eq!(
            w.sandboxes.get(&adam, &main.name).await.unwrap().reach,
            applied
        );
        assert_eq!(
            refusal(
                w.sandboxes
                    .set_reach(&eve, &eves.name, reach(&["8080/udp"]))
                    .await
            ),
            "this Corral does not offer reach"
        );

        w.sandboxes.restart(&adam, &main.name).await.unwrap();
        assert_eq!(w.engine.reach(&main.id).await.unwrap(), None);
        let calls = w.engine.calls();
        let Some(EngineCall::Start {
            spec: Some(spec), ..
        }) = calls.last()
        else {
            panic!("{calls:?}");
        };
        assert_eq!(spec.reach, None);

        offer_reach(&w, &root, offering(AllowedPorts::Any)).await;
        w.sandboxes.restart(&adam, &main.name).await.unwrap();
        assert_eq!(
            w.sandboxes.get(&adam, &main.name).await.unwrap().reach,
            applied
        );
    }

    #[tokio::test]
    async fn a_sandbox_made_with_reach_is_held_to_the_same_settings() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let adam = w.member("adam").await;
        let with_reach = |name: &str, texts: &[&str]| CreateSandbox {
            reach: Some(reach(texts)),
            ..request(name, None, None)
        };

        assert_eq!(
            refusal(
                w.sandboxes
                    .create(&adam, with_reach("web", &["8080/tcp"]))
                    .await
            ),
            "this Corral does not offer reach"
        );
        offer_reach(&w, &root, offering(AllowedPorts::Any)).await;
        let made = w
            .sandboxes
            .create(&adam, with_reach("web", &["8080/tcp"]))
            .await
            .unwrap();
        assert_eq!(
            made.reach,
            Some(SandboxReach {
                requested: Some(reach(&["8080/tcp"])),
                reached: Some(at("10.0.0.1", &["8080/tcp"])),
                stale: false,
            })
        );
        assert_eq!(
            w.sandboxes.get(&adam, &made.sandbox.name).await.unwrap(),
            made
        );

        assert_eq!(
            past_allowance(
                w.sandboxes
                    .create(&adam, with_reach("game", &["25565/tcp"]))
                    .await
            ),
            "you already have 1 sandbox with reach, the most this Corral allows"
        );
        let names: Vec<String> = w
            .sandboxes
            .list(&adam)
            .await
            .unwrap()
            .into_iter()
            .map(|view| view.sandbox.name.to_string())
            .collect();
        assert_eq!(names, ["web"]);
    }
}
