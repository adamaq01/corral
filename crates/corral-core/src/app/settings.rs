use std::fmt::Display;
use std::sync::Arc;

use async_trait::async_trait;
use ipnet::Ipv4Net;
use tracing::info;

use super::{Catalog, CatalogDefaults, ImageOption, NamedImages, SizePreset, Source};
use crate::domain::{
    Admin, HostnameTemplates, ImageKey, Port, ReachRequest, Sandbox, SandboxImage, SizeKey, User,
    UserId, refuse_repeated,
};
use crate::ports::{RunningLimit, SandboxRepo, SettingsRepo, UserRepo};
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_sandboxes_per_member: usize,
    pub max_running: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_sandboxes_per_member: 5,
            max_running: 6,
        }
    }
}

/// A registry Corral pulls sandbox images from or reads their sizes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registry {
    /// The registry's host, with its port if it has one, such as `registry.example.lan:5000`.
    pub registry: String,
    pub username: Option<String>,
    /// The environment variable holding the password or token, which settings never hold.
    pub password_env: Option<String>,
    /// Whether Corral reads image sizes from it over plain HTTP.
    pub plain_http: bool,
    pub source: Source,
}

impl Registry {
    fn check(&self) -> Result<()> {
        if self.registry.is_empty() {
            return Err(Error::Invalid("a registry needs a host".to_owned()));
        }
        if self.username.is_some() != self.password_env.is_some() {
            return Err(Error::Invalid(format!(
                "registry \"{}\" needs both a username and a password variable, or neither",
                self.registry
            )));
        }
        Ok(())
    }
}

/// How many sandboxes one member may have, in place of the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allowance {
    pub max_sandboxes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AllowedPorts {
    Any,
    Only(Vec<Port>),
}

impl AllowedPorts {
    pub fn check(&self) -> Result<()> {
        match self {
            Self::Any => Ok(()),
            Self::Only(ports) if ports.is_empty() => {
                Err(Error::Invalid("reach.ports lists no port".to_owned()))
            }
            Self::Only(ports) => refuse_repeated(ports),
        }
    }
}

/// Whether members may ask for an address on the home network, for how many of their sandboxes
/// at once, and on which ports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReachSettings {
    pub enabled: bool,
    pub max_per_member: usize,
    pub ports: AllowedPorts,
}

impl Default for ReachSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_per_member: 1,
            ports: AllowedPorts::Any,
        }
    }
}

impl ReachSettings {
    /// Refuses a request when members may not ask for reach, or for a port the admin does not
    /// allow.
    pub fn check(&self, request: &ReachRequest) -> Result<()> {
        if !self.enabled {
            return Err(Error::Invalid(
                "this Corral does not offer reach".to_owned(),
            ));
        }
        let AllowedPorts::Only(allowed) = &self.ports else {
            return Ok(());
        };
        match request.ports().iter().find(|port| !allowed.contains(port)) {
            Some(port) => {
                let allowed: Vec<String> = allowed.iter().map(ToString::to_string).collect();
                Err(Error::Invalid(format!(
                    "port {port} is not offered; the admin allows {}",
                    allowed.join(", ")
                )))
            }
            None => Ok(()),
        }
    }
}

/// Whether members may expose their sandboxes' ports outside the home network, how many at once
/// per member, the templates that name public hostnames, and the range private addresses come
/// from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicSettings {
    pub enabled: bool,
    pub max_per_member: usize,
    pub templates: HostnameTemplates,
    pub private_pool: Option<Ipv4Net>,
}

impl Default for PublicSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_per_member: 4,
            templates: HostnameTemplates::default(),
            private_pool: None,
        }
    }
}

/// What the config file sets, which settings show locked.
#[derive(Clone, Debug, Default)]
pub struct Configured {
    pub images: Vec<ImageOption>,
    pub sizes: Vec<SizePreset>,
    pub defaults: Option<CatalogDefaults>,
    pub named_images: Option<NamedImages>,
    pub max_sandboxes_per_member: Option<usize>,
    pub max_running: Option<usize>,
    pub registries: Vec<Registry>,
    pub reach_enabled: Option<bool>,
    pub reach_max_per_member: Option<usize>,
    pub reach_ports: Option<AllowedPorts>,
    pub public_enabled: Option<bool>,
    pub public_max_per_member: Option<usize>,
    pub public_templates: Option<HostnameTemplates>,
    pub public_private_pool: Option<Ipv4Net>,
}

/// The database part of the catalog, as the admin saves it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CatalogChange {
    pub images: Vec<ImageOption>,
    pub sizes: Vec<SizePreset>,
    pub defaults: Option<CatalogDefaults>,
    pub named_images: Option<NamedImages>,
}

/// A value and who owns it. The admin changes only what the database owns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Locked<T> {
    pub value: T,
    pub source: Source,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogView {
    pub catalog: Catalog,
    pub defaults: Locked<CatalogDefaults>,
    /// The stored defaults name an image or a size the catalog does not offer, and its first
    /// stands in.
    pub defaults_fell_back: bool,
    pub named_images: Locked<Option<NamedImages>>,
    /// Stored entries whose keys the config also sets, so the catalog resolves the config's.
    pub shadowed_images: Vec<ImageKey>,
    pub shadowed_sizes: Vec<SizeKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitsView {
    pub max_sandboxes_per_member: Locked<usize>,
    pub max_running: Locked<usize>,
}

/// The database part of the limits. `None` leaves the built-in default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LimitsChange {
    pub max_sandboxes_per_member: Option<usize>,
    pub max_running: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReachView {
    pub enabled: Locked<bool>,
    pub max_per_member: Locked<usize>,
    pub ports: Locked<AllowedPorts>,
}

/// The database part of the reach settings. `None` leaves the built-in default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReachChange {
    pub enabled: Option<bool>,
    pub max_per_member: Option<usize>,
    pub ports: Option<AllowedPorts>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicView {
    /// The config sets a tunnel, which turning exposing on needs.
    pub tunnel_available: bool,
    pub enabled: Locked<bool>,
    pub max_per_member: Locked<usize>,
    pub templates: Locked<HostnameTemplates>,
    pub private_pool: Locked<Option<Ipv4Net>>,
}

/// The database part of the public settings. `None` leaves the built-in default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublicChange {
    pub enabled: Option<bool>,
    pub max_per_member: Option<usize>,
    pub templates: Option<HostnameTemplates>,
    pub private_pool: Option<Ipv4Net>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistriesView {
    pub registries: Vec<Registry>,
    /// Hosts of stored rows the config also sets.
    pub shadowed: Vec<String>,
}

/// What the service offers: what the config file sets, locked, merged with what the admin keeps
/// in the database, which is read on every use so a change applies at once.
#[derive(Clone)]
pub struct Settings {
    repo: Arc<dyn SettingsRepo>,
    sandboxes: Arc<dyn SandboxRepo>,
    users: Arc<dyn UserRepo>,
    configured: Arc<Configured>,
    tunnel_available: bool,
}

impl Settings {
    /// `tunnel_available` says whether the config sets a tunnel, which exposing needs.
    #[must_use]
    pub fn new(
        repo: Arc<dyn SettingsRepo>,
        sandboxes: Arc<dyn SandboxRepo>,
        users: Arc<dyn UserRepo>,
        configured: Configured,
        tunnel_available: bool,
    ) -> Self {
        Self {
            repo,
            sandboxes,
            users,
            configured: Arc::new(configured),
            tunnel_available,
        }
    }

    pub async fn catalog(&self) -> Result<Catalog> {
        Ok(self.catalog_view().await?.catalog)
    }

    pub async fn catalog_view(&self) -> Result<CatalogView> {
        CatalogMerge::of(&self.configured, self.repo.catalog().await?)
            .view()
            .map_err(|error| Error::internal("merged catalog", error))
    }

    /// Refuses what the config sets, and removing an entry a sandbox was made from.
    pub async fn set_catalog(&self, admin: &Admin, change: CatalogChange) -> Result<()> {
        let configured = &self.configured;
        refuse_configured(&configured.images, &change.images)?;
        refuse_configured(&configured.sizes, &change.sizes)?;
        if configured.defaults.is_some() && change.defaults.is_some() {
            return Err(Error::Invalid("the defaults are set in config".to_owned()));
        }
        if configured.named_images.is_some() && change.named_images.is_some() {
            return Err(Error::Invalid("named images are set in config".to_owned()));
        }
        if change
            .named_images
            .as_ref()
            .is_some_and(|named| named.registries.is_empty())
        {
            return Err(Error::Invalid("named images list no registry".to_owned()));
        }
        let before = CatalogMerge::of(configured, self.repo.catalog().await?);
        let after = CatalogMerge::of(configured, Some(change.clone()));
        self.refuse_removing_used(&before, &after).await?;
        let defaults = change
            .defaults
            .clone()
            .unwrap_or_else(|| after.defaults.value.clone());
        Catalog::new(after.images, after.sizes, defaults)?;
        self.repo.set_catalog(&change).await?;
        changed(admin, "catalog");
        Ok(())
    }

    pub async fn limits(&self) -> Result<Limits> {
        let view = self.limits_view().await?;
        Ok(Limits {
            max_sandboxes_per_member: view.max_sandboxes_per_member.value,
            max_running: view.max_running.value,
        })
    }

    pub async fn limits_view(&self) -> Result<LimitsView> {
        let stored = self.repo.limits().await?;
        let builtin = Limits::default();
        Ok(LimitsView {
            max_sandboxes_per_member: locked(
                self.configured.max_sandboxes_per_member,
                stored.max_sandboxes_per_member,
                builtin.max_sandboxes_per_member,
            ),
            max_running: locked(
                self.configured.max_running,
                stored.max_running,
                builtin.max_running,
            ),
        })
    }

    pub async fn set_limits(&self, admin: &Admin, change: LimitsChange) -> Result<()> {
        for (name, configured, changed) in [
            (
                "max_sandboxes_per_member",
                self.configured.max_sandboxes_per_member,
                change.max_sandboxes_per_member,
            ),
            (
                "max_running",
                self.configured.max_running,
                change.max_running,
            ),
        ] {
            if changed == Some(0) {
                return Err(Error::Invalid("limits must be at least 1".to_owned()));
            }
            refuse_locked(name, configured.as_ref(), changed.as_ref())?;
        }
        self.repo.set_limits(&change).await?;
        changed(admin, "limits");
        Ok(())
    }

    pub async fn reach(&self) -> Result<ReachSettings> {
        let view = self.reach_view().await?;
        Ok(ReachSettings {
            enabled: view.enabled.value,
            max_per_member: view.max_per_member.value,
            ports: view.ports.value,
        })
    }

    pub async fn reach_view(&self) -> Result<ReachView> {
        let stored = self.repo.reach().await?.unwrap_or_default();
        let builtin = ReachSettings::default();
        let configured = &self.configured;
        Ok(ReachView {
            enabled: locked(configured.reach_enabled, stored.enabled, builtin.enabled),
            max_per_member: locked(
                configured.reach_max_per_member,
                stored.max_per_member,
                builtin.max_per_member,
            ),
            ports: locked(configured.reach_ports.clone(), stored.ports, builtin.ports),
        })
    }

    pub async fn set_reach(&self, admin: &Admin, change: ReachChange) -> Result<()> {
        let configured = &self.configured;
        refuse_locked(
            "reach.enabled",
            configured.reach_enabled.as_ref(),
            change.enabled.as_ref(),
        )?;
        refuse_locked(
            "reach.max_per_member",
            configured.reach_max_per_member.as_ref(),
            change.max_per_member.as_ref(),
        )?;
        refuse_locked(
            "reach.ports",
            configured.reach_ports.as_ref(),
            change.ports.as_ref(),
        )?;
        if change.max_per_member == Some(0) {
            return Err(Error::Invalid(
                "reach.max_per_member must be at least 1".to_owned(),
            ));
        }
        if let Some(ports) = &change.ports {
            ports.check()?;
        }
        self.repo.set_reach(&change).await?;
        changed(admin, "reach");
        Ok(())
    }

    pub async fn public(&self) -> Result<PublicSettings> {
        let view = self.public_view().await?;
        Ok(PublicSettings {
            enabled: view.enabled.value,
            max_per_member: view.max_per_member.value,
            templates: view.templates.value,
            private_pool: view.private_pool.value,
        })
    }

    pub async fn public_view(&self) -> Result<PublicView> {
        let stored = self.repo.public().await?.unwrap_or_default();
        let builtin = PublicSettings::default();
        let configured = &self.configured;
        Ok(PublicView {
            tunnel_available: self.tunnel_available,
            enabled: locked(configured.public_enabled, stored.enabled, builtin.enabled),
            max_per_member: locked(
                configured.public_max_per_member,
                stored.max_per_member,
                builtin.max_per_member,
            ),
            templates: locked(
                configured.public_templates.clone(),
                stored.templates,
                builtin.templates,
            ),
            private_pool: locked(
                configured.public_private_pool.map(Some),
                stored.private_pool.map(Some),
                builtin.private_pool,
            ),
        })
    }

    /// Refuses what the config sets, and turning exposing on in a Corral without a tunnel.
    pub async fn set_public(&self, admin: &Admin, change: PublicChange) -> Result<()> {
        let configured = &self.configured;
        refuse_locked(
            "public.enabled",
            configured.public_enabled.as_ref(),
            change.enabled.as_ref(),
        )?;
        refuse_locked(
            "public.max_per_member",
            configured.public_max_per_member.as_ref(),
            change.max_per_member.as_ref(),
        )?;
        refuse_locked(
            "public.templates",
            configured.public_templates.as_ref(),
            change.templates.as_ref(),
        )?;
        refuse_locked(
            "public.private_pool",
            configured.public_private_pool.as_ref(),
            change.private_pool.as_ref(),
        )?;
        if change.max_per_member == Some(0) {
            return Err(Error::Invalid(
                "public.max_per_member must be at least 1".to_owned(),
            ));
        }
        if change.enabled == Some(true) && !self.tunnel_available {
            return Err(Error::Invalid(
                "this Corral has no tunnel; set [tunnel] in the config file first".to_owned(),
            ));
        }
        self.repo.set_public(&change).await?;
        changed(admin, "public");
        Ok(())
    }

    pub async fn registries(&self) -> Result<Vec<Registry>> {
        Ok(self.registries_view().await?.registries)
    }

    pub async fn registries_view(&self) -> Result<RegistriesView> {
        let configured = &self.configured.registries;
        let (shadowed, stored): (Vec<_>, Vec<_>) = self
            .repo
            .registries()
            .await?
            .into_iter()
            .partition(|row| lists(configured, &row.registry));
        Ok(RegistriesView {
            registries: configured
                .iter()
                .cloned()
                .map(|row| owned_by(row, Source::Config))
                .chain(
                    stored
                        .into_iter()
                        .map(|row| owned_by(row, Source::Database)),
                )
                .collect(),
            shadowed: shadowed.into_iter().map(|row| row.registry).collect(),
        })
    }

    /// Refuses a host the config sets, or one listed twice, in any case.
    pub async fn set_registries(&self, admin: &Admin, registries: Vec<Registry>) -> Result<()> {
        for (index, row) in registries.iter().enumerate() {
            row.check()?;
            if lists(&self.configured.registries, &row.registry) {
                return Err(Error::Invalid(format!(
                    "registry \"{}\" is set in config",
                    row.registry
                )));
            }
            if lists(&registries[..index], &row.registry) {
                return Err(Error::Invalid(format!(
                    "registry \"{}\" is listed twice",
                    row.registry
                )));
            }
        }
        self.repo.set_registries(&registries).await?;
        changed(admin, "registries");
        Ok(())
    }

    pub async fn allowance(&self, user: UserId) -> Result<Option<Allowance>> {
        self.repo.allowance(user).await
    }

    /// The user it is set for.
    pub async fn set_allowance(
        &self,
        admin: &Admin,
        user: UserId,
        allowance: Option<Allowance>,
    ) -> Result<User> {
        if allowance.is_some_and(|allowance| allowance.max_sandboxes == 0) {
            return Err(Error::Invalid("allowances must be at least 1".to_owned()));
        }
        let user = self
            .users
            .get(user)
            .await?
            .ok_or_else(|| Error::NotFound(format!("user {}", user.0)))?;
        self.repo.set_allowance(user.id, allowance.as_ref()).await?;
        let (admin, handle) = (admin.handle(), &user.handle);
        info!(%admin, kind = %"allowance", user = %handle, "changed the settings");
        Ok(user)
    }

    /// The user they are set for. With `None`, the user's hostnames come from the settings'
    /// templates.
    pub async fn set_hostname_templates(
        &self,
        admin: &Admin,
        user: UserId,
        templates: Option<HostnameTemplates>,
    ) -> Result<User> {
        let user = self
            .users
            .get(user)
            .await?
            .ok_or_else(|| Error::NotFound(format!("user {}", user.0)))?;
        self.users
            .set_hostname_templates(user.id, templates.as_ref())
            .await?;
        let (admin, handle) = (admin.handle(), &user.handle);
        info!(%admin, kind = %"hostname templates", user = %handle, "changed the settings");
        Ok(User {
            hostname_templates: templates,
            ..user
        })
    }

    pub async fn max_sandboxes_for(&self, user: UserId) -> Result<usize> {
        match self.repo.allowance(user).await? {
            Some(allowance) => Ok(allowance.max_sandboxes),
            None => Ok(self.limits().await?.max_sandboxes_per_member),
        }
    }

    async fn refuse_removing_used(
        &self,
        before: &CatalogMerge,
        after: &CatalogMerge,
    ) -> Result<()> {
        let sandboxes = self.sandboxes.list_all().await?;
        let Some((entry, used)) = removed_in_use(&before.images, &after.images, &sandboxes)
            .or_else(|| removed_in_use(&before.sizes, &after.sizes, &sandboxes))
        else {
            return Ok(());
        };
        let mut names = Vec::with_capacity(used.len());
        for sandbox in used {
            let owner = self.users.get(sandbox.owner).await?.ok_or_else(|| {
                Error::internal("store", format!("sandbox {} has no owner", sandbox.id.0))
            })?;
            names.push(format!("{}.{}", sandbox.name, owner.handle));
        }
        Err(Error::Invalid(format!(
            "{entry} is used by {}; disable it instead of removing it",
            names.join(", ")
        )))
    }
}

#[async_trait]
impl RunningLimit for Settings {
    async fn max_running(&self) -> Result<usize> {
        Ok(self.limits().await?.max_running)
    }
}

/// The catalog the config and the database make together, before `Catalog::new` checks it.
struct CatalogMerge {
    images: Vec<ImageOption>,
    sizes: Vec<SizePreset>,
    defaults: Locked<CatalogDefaults>,
    defaults_fell_back: bool,
    named_images: Locked<Option<NamedImages>>,
    shadowed_images: Vec<ImageKey>,
    shadowed_sizes: Vec<SizeKey>,
}

impl CatalogMerge {
    /// Configured entries first, then stored ones whose keys the config does not set, and the
    /// built-in entries of a kind neither has. The defaults and named images are the config's
    /// where it sets them.
    fn of(configured: &Configured, stored: Option<CatalogChange>) -> Self {
        let builtin = Catalog::builtin();
        let stored = stored.unwrap_or_default();
        let (images, shadowed_images) =
            merge_entries(&configured.images, stored.images, builtin.images());
        let (sizes, shadowed_sizes) =
            merge_entries(&configured.sizes, stored.sizes, builtin.sizes());
        let (defaults, defaults_fell_back) = if let Some(defaults) = &configured.defaults {
            (
                Locked {
                    value: defaults.clone(),
                    source: Source::Config,
                },
                false,
            )
        } else {
            let (stored_image, stored_size) = stored
                .defaults
                .map(|defaults| (defaults.image, defaults.size))
                .unzip();
            let (image, image_fell_back) =
                default_key(&images, stored_image, &builtin.defaults().image);
            let (size, size_fell_back) = default_key(&sizes, stored_size, &builtin.defaults().size);
            (
                Locked {
                    value: CatalogDefaults { image, size },
                    source: Source::Database,
                },
                image_fell_back || size_fell_back,
            )
        };
        let named_images = match &configured.named_images {
            Some(named) => Locked {
                value: Some(named.clone()),
                source: Source::Config,
            },
            None => Locked {
                value: stored.named_images,
                source: Source::Database,
            },
        };
        Self {
            images,
            sizes,
            defaults,
            defaults_fell_back,
            named_images,
            shadowed_images,
            shadowed_sizes,
        }
    }

    fn view(self) -> Result<CatalogView> {
        let catalog = Catalog::new(self.images, self.sizes, self.defaults.value.clone())?;
        let catalog = match &self.named_images.value {
            Some(named) => catalog.with_named_images(named.clone()),
            None => catalog,
        };
        Ok(CatalogView {
            catalog,
            defaults: self.defaults,
            defaults_fell_back: self.defaults_fell_back,
            named_images: self.named_images,
            shadowed_images: self.shadowed_images,
            shadowed_sizes: self.shadowed_sizes,
        })
    }
}

trait CatalogEntry: Clone {
    type Key: Clone + PartialEq + Display;
    const KIND: &'static str;
    fn key(&self) -> &Self::Key;
    fn enabled(&self) -> bool;
    fn owned_by(self, source: Source) -> Self;
    fn made(&self, sandbox: &Sandbox) -> bool;
}

impl CatalogEntry for ImageOption {
    type Key = ImageKey;
    const KIND: &'static str = "image";

    fn key(&self) -> &ImageKey {
        &self.key
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    fn owned_by(self, source: Source) -> Self {
        Self { source, ..self }
    }

    fn made(&self, sandbox: &Sandbox) -> bool {
        matches!(&sandbox.image, SandboxImage::Catalog(key) if *key == self.key)
    }
}

impl CatalogEntry for SizePreset {
    type Key = SizeKey;
    const KIND: &'static str = "size";

    fn key(&self) -> &SizeKey {
        &self.key
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    fn owned_by(self, source: Source) -> Self {
        Self { source, ..self }
    }

    fn made(&self, sandbox: &Sandbox) -> bool {
        sandbox.size == self.key
    }
}

fn has<T: CatalogEntry>(entries: &[T], key: &T::Key) -> bool {
    entries.iter().any(|entry| entry.key() == key)
}

/// The merged entries, and the keys of stored entries the config shadows.
fn merge_entries<T: CatalogEntry>(
    configured: &[T],
    stored: Vec<T>,
    builtin: &[T],
) -> (Vec<T>, Vec<T::Key>) {
    let (shadowed, stored): (Vec<T>, Vec<T>) = stored
        .into_iter()
        .partition(|entry| has(configured, entry.key()));
    let mut merged: Vec<T> = configured
        .iter()
        .cloned()
        .map(|entry| entry.owned_by(Source::Config))
        .chain(
            stored
                .into_iter()
                .map(|entry| entry.owned_by(Source::Database)),
        )
        .collect();
    if merged.is_empty() {
        merged = builtin.to_vec();
    }
    let shadowed = shadowed.iter().map(|entry| entry.key().clone()).collect();
    (merged, shadowed)
}

/// The stored default where the entries offer it, else the first they offer, and whether it fell
/// back. Entries offering nothing fail `Catalog::new` whatever the default, so `otherwise` only
/// fills the place.
fn default_key<T: CatalogEntry>(
    entries: &[T],
    stored: Option<T::Key>,
    otherwise: &T::Key,
) -> (T::Key, bool) {
    let offered = |key: &T::Key| {
        entries
            .iter()
            .any(|entry| entry.enabled() && entry.key() == key)
    };
    match stored {
        Some(key) if offered(&key) => (key, false),
        stored => {
            let first = entries
                .iter()
                .find(|entry| entry.enabled())
                .map_or(otherwise, CatalogEntry::key);
            (first.clone(), stored.is_some())
        }
    }
}

fn refuse_configured<T: CatalogEntry>(configured: &[T], change: &[T]) -> Result<()> {
    match change.iter().find(|entry| has(configured, entry.key())) {
        Some(entry) => Err(Error::Invalid(format!(
            "{} \"{}\" is set in config",
            T::KIND,
            entry.key()
        ))),
        None => Ok(()),
    }
}

/// The first entry the change removes that a sandbox was made from, as `image "key"`, with those
/// sandboxes.
fn removed_in_use<'a, T: CatalogEntry>(
    before: &[T],
    after: &[T],
    sandboxes: &'a [Sandbox],
) -> Option<(String, Vec<&'a Sandbox>)> {
    before
        .iter()
        .filter(|entry| !has(after, entry.key()))
        .map(|entry| {
            let used: Vec<_> = sandboxes
                .iter()
                .filter(|sandbox| entry.made(sandbox))
                .collect();
            (format!("{} \"{}\"", T::KIND, entry.key()), used)
        })
        .find(|(_, used)| !used.is_empty())
}

fn refuse_locked<T>(name: &str, configured: Option<&T>, changed: Option<&T>) -> Result<()> {
    if configured.is_some() && changed.is_some() {
        return Err(Error::Invalid(format!("{name} is set in config")));
    }
    Ok(())
}

fn locked<T>(configured: Option<T>, stored: Option<T>, builtin: T) -> Locked<T> {
    match configured {
        Some(value) => Locked {
            value,
            source: Source::Config,
        },
        None => Locked {
            value: stored.unwrap_or(builtin),
            source: Source::Database,
        },
    }
}

fn lists(registries: &[Registry], host: &str) -> bool {
    registries
        .iter()
        .any(|row| row.registry.eq_ignore_ascii_case(host))
}

fn owned_by(row: Registry, source: Source) -> Registry {
    Registry { source, ..row }
}

fn changed(admin: &Admin, kind: &str) {
    info!(admin = %admin.handle(), %kind, "changed the settings");
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;
    use std::num::NonZeroU64;
    use std::sync::Arc;

    use ipnet::Ipv4Net;
    use uuid::Uuid;

    use super::{
        Allowance, AllowedPorts, CatalogChange, Configured, Limits, LimitsChange, Locked,
        PublicChange, PublicSettings, ReachChange, ReachSettings, Registry, Settings,
    };
    use crate::app::{Catalog, CatalogDefaults, ImageOption, NamedImages, Source};
    use crate::domain::Shared;
    use crate::domain::{HostnameTemplates, ImageKey, Port, SizeKey, UserId};
    use crate::fakes::{
        Logs, MAX_SANDBOXES, MemorySettingsRepo, World, admin_proof, catalog, catalog_change,
        image_option, shared_variable,
    };
    use crate::ports::SettingsRepo;
    use crate::{Error, Result};

    fn image(key: &str) -> ImageKey {
        ImageKey::parse(key).unwrap()
    }

    fn size(key: &str) -> SizeKey {
        SizeKey::parse(key).unwrap()
    }

    fn invalid<T: Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("{other:?}"),
        }
    }

    fn over(w: &World, configured: Configured) -> Settings {
        Settings::new(
            w.settings_repo.clone(),
            w.sandbox_repo.clone(),
            w.users.clone(),
            configured,
            false,
        )
    }

    fn registry(host: &str) -> Registry {
        Registry {
            registry: host.to_owned(),
            username: None,
            password_env: None,
            plain_http: false,
            source: Source::Database,
        }
    }

    fn disabled(image: ImageOption) -> ImageOption {
        ImageOption {
            enabled: false,
            ..image
        }
    }

    fn only(ports: &[&str]) -> AllowedPorts {
        AllowedPorts::Only(
            ports
                .iter()
                .map(|port| Port::parse(port).unwrap())
                .collect(),
        )
    }

    #[tokio::test]
    async fn each_settings_change_is_logged_with_its_admin_and_kind() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let adam = w.member("adam").await;
        let logs = Logs::capture();
        let limits = LimitsChange {
            max_sandboxes_per_member: Some(3),
            max_running: None,
        };
        w.settings.set_limits(&root, limits).await.unwrap();
        let allowance = Allowance { max_sandboxes: 5 };
        w.settings
            .set_allowance(&root, adam.id, Some(allowance))
            .await
            .unwrap();
        w.settings
            .set_catalog(&root, catalog_change(&catalog()))
            .await
            .unwrap();
        w.settings.set_registries(&root, Vec::new()).await.unwrap();
        let reach = ReachChange {
            enabled: Some(true),
            ..ReachChange::default()
        };
        w.settings.set_reach(&root, reach).await.unwrap();
        let shared = shared_variable("NPM_TOKEN", "the-shared-secret", Shared::Offered);
        w.setup.create_shared(&root, shared).await.unwrap();

        let changed: Vec<_> = logs
            .of("changed the settings")
            .into_iter()
            .map(|line| {
                line.split("changed the settings ")
                    .nth(1)
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            changed,
            [
                "admin=root kind=limits",
                "admin=root kind=allowance user=adam",
                "admin=root kind=catalog",
                "admin=root kind=registries",
                "admin=root kind=reach",
                "admin=root kind=shared_setup entry=\"variable NPM_TOKEN\"",
            ]
        );
        assert!(!logs.lines().join("\n").contains("the-shared-secret"));
    }

    #[tokio::test]
    async fn nothing_configured_or_stored_is_the_builtin_catalog_and_default_limits() {
        let w = World::new();
        let settings = Settings::new(
            Arc::new(MemorySettingsRepo::default()),
            w.sandbox_repo.clone(),
            w.users.clone(),
            Configured::default(),
            false,
        );
        assert_eq!(settings.catalog().await.unwrap(), Catalog::builtin());
        assert_eq!(
            settings.limits().await.unwrap(),
            Limits {
                max_sandboxes_per_member: 5,
                max_running: 6,
            }
        );
    }

    #[tokio::test]
    async fn the_builtin_catalog_is_marked_builtin_and_replaceable() {
        let w = World::new();
        w.settings_repo
            .set_catalog(&CatalogChange::default())
            .await
            .unwrap();
        let root = admin_proof(&w.admin("root").await);
        let builtin = w.settings.catalog().await.unwrap();
        assert!(
            builtin
                .images()
                .iter()
                .map(|image| image.source)
                .chain(builtin.sizes().iter().map(|size| size.source))
                .all(|source| source == Source::Builtin)
        );

        let ubuntu = CatalogChange {
            images: vec![image_option("ubuntu", "docker.io/library/ubuntu:24.04")],
            ..CatalogChange::default()
        };
        w.settings.set_catalog(&root, ubuntu).await.unwrap();
        assert_eq!(
            w.settings
                .catalog()
                .await
                .unwrap()
                .images()
                .iter()
                .map(|image| (image.key.as_str(), image.source))
                .collect::<Vec<_>>(),
            [("ubuntu", Source::Database)]
        );

        w.settings_repo
            .set_catalog(&CatalogChange::default())
            .await
            .unwrap();
        let adam = w.member("adam").await;
        w.sandbox(&adam, "main").await;
        let debian = CatalogChange {
            images: vec![image_option("debian", "docker.io/library/debian:13")],
            ..CatalogChange::default()
        };
        assert_eq!(
            invalid(w.settings.set_catalog(&root, debian).await),
            "image \"ubuntu\" is used by main.adam; disable it instead of removing it"
        );
    }

    #[tokio::test]
    async fn config_entries_come_first_and_are_locked() {
        let w = World::with_configured(Configured {
            images: vec![image_option("ubuntu", "docker.io/library/ubuntu:24.04")],
            ..Configured::default()
        });
        let root = admin_proof(&w.admin("root").await);
        let storing = |images| CatalogChange {
            images,
            sizes: catalog().sizes().to_vec(),
            defaults: None,
            named_images: None,
        };
        assert_eq!(
            invalid(
                w.settings
                    .set_catalog(&root, storing(vec![image_option("ubuntu", "ubuntu:25.04")]))
                    .await
            ),
            "image \"ubuntu\" is set in config"
        );
        w.settings
            .set_catalog(
                &root,
                storing(vec![image_option("debian", "docker.io/library/debian:13")]),
            )
            .await
            .unwrap();
        let merged = w.settings.catalog().await.unwrap();
        assert_eq!(
            merged
                .images()
                .iter()
                .map(|image| (image.key.as_str(), image.source))
                .collect::<Vec<_>>(),
            [("ubuntu", Source::Config), ("debian", Source::Database)]
        );
    }

    #[tokio::test]
    async fn a_config_entry_shadows_a_stored_entry_with_its_key() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let mut change = catalog_change(&catalog());
        change
            .images
            .push(image_option("debian", "registry.lan/debian:1"));
        w.settings.set_catalog(&root, change).await.unwrap();
        assert_eq!(w.settings.catalog_view().await.unwrap().shadowed_images, []);

        let configured = over(
            &w,
            Configured {
                images: vec![image_option("debian", "registry.lan/debian:2")],
                ..Configured::default()
            },
        );
        assert_eq!(
            configured
                .catalog()
                .await
                .unwrap()
                .image(Some(&image("debian")))
                .unwrap()
                .reference,
            "registry.lan/debian:2"
        );
        assert_eq!(
            configured.catalog_view().await.unwrap().shadowed_images,
            [image("debian")]
        );
    }

    #[tokio::test]
    async fn a_stored_default_that_names_a_vanished_key_falls_back() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let mut change = catalog_change(&catalog());
        change
            .images
            .push(image_option("debian", "registry.lan/debian:1"));
        change.defaults = Some(CatalogDefaults {
            image: image("debian"),
            size: size("small"),
        });
        w.settings.set_catalog(&root, change).await.unwrap();
        let stored = w.settings.catalog_view().await.unwrap();
        assert_eq!(stored.catalog.image(None).unwrap().key, image("debian"));
        assert!(!stored.defaults_fell_back);

        let configured = over(
            &w,
            Configured {
                images: vec![disabled(image_option("debian", "registry.lan/debian:2"))],
                ..Configured::default()
            },
        );
        assert_eq!(
            configured.catalog().await.unwrap().image(None).unwrap().key,
            image("base")
        );
        let view = configured.catalog_view().await.unwrap();
        assert!(view.defaults_fell_back);
        assert_eq!(
            view.defaults,
            Locked {
                value: CatalogDefaults {
                    image: image("base"),
                    size: size("small"),
                },
                source: Source::Database,
            }
        );

        let mut naming_disabled = catalog_change(&catalog());
        naming_disabled.defaults = Some(CatalogDefaults {
            image: image("tools"),
            size: size("small"),
        });
        assert_eq!(
            invalid(w.settings.set_catalog(&root, naming_disabled).await),
            "the default image \"tools\" is not an enabled image"
        );
    }

    #[tokio::test]
    async fn a_merge_with_nothing_enabled_is_an_internal_error() {
        let w = World::new();
        let settings = Settings::new(
            Arc::new(MemorySettingsRepo::default()),
            w.sandbox_repo.clone(),
            w.users.clone(),
            Configured {
                images: vec![disabled(image_option("ubuntu", "ubuntu:24.04"))],
                ..Configured::default()
            },
            false,
        );
        assert!(matches!(
            settings.catalog().await,
            Err(Error::Internal { .. })
        ));
        assert!(matches!(
            settings.catalog_view().await,
            Err(Error::Internal { .. })
        ));
    }

    #[tokio::test]
    async fn set_catalog_refuses_removing_what_a_sandbox_uses() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        w.sandbox(&adam, "main").await;
        w.sandbox(&eve, "docs").await;
        let fakes = catalog();
        let base = fakes.image(Some(&image("base"))).unwrap().clone();
        let tools = ImageOption {
            enabled: true,
            ..fakes.image(Some(&image("tools"))).unwrap().clone()
        };
        let storing = |images| CatalogChange {
            images,
            sizes: fakes.sizes().to_vec(),
            defaults: Some(CatalogDefaults {
                image: image("tools"),
                size: size("small"),
            }),
            named_images: None,
        };
        assert_eq!(
            invalid(
                w.settings
                    .set_catalog(&root, storing(vec![tools.clone()]))
                    .await
            ),
            "image \"base\" is used by main.adam, docs.eve; disable it instead of removing it"
        );
        w.settings
            .set_catalog(&root, storing(vec![disabled(base), tools]))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn set_catalog_refuses_named_images_with_no_registry() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let mut change = catalog_change(&catalog());
        change.named_images = Some(NamedImages {
            registries: Vec::new(),
            max_bytes: NonZeroU64::new(1 << 30).unwrap(),
        });
        assert_eq!(
            invalid(w.settings.set_catalog(&root, change).await),
            "named images list no registry"
        );
        assert_eq!(w.settings.catalog().await.unwrap().named_images(), None);
    }

    #[tokio::test]
    async fn limits_lock_per_field() {
        let w = World::with_configured(Configured {
            max_running: Some(3),
            ..Configured::default()
        });
        let root = admin_proof(&w.admin("root").await);
        assert_eq!(
            w.settings.limits_view().await.unwrap().max_running,
            Locked {
                value: 3,
                source: Source::Config,
            }
        );
        assert_eq!(
            invalid(
                w.settings
                    .set_limits(
                        &root,
                        LimitsChange {
                            max_sandboxes_per_member: None,
                            max_running: Some(9),
                        },
                    )
                    .await
            ),
            "max_running is set in config"
        );
        assert_eq!(
            invalid(
                w.settings
                    .set_limits(
                        &root,
                        LimitsChange {
                            max_sandboxes_per_member: Some(0),
                            max_running: None,
                        },
                    )
                    .await
            ),
            "limits must be at least 1"
        );
        w.settings
            .set_limits(
                &root,
                LimitsChange {
                    max_sandboxes_per_member: Some(2),
                    max_running: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            w.settings.limits().await.unwrap(),
            Limits {
                max_sandboxes_per_member: 2,
                max_running: 3,
            }
        );
        assert_eq!(
            w.settings
                .limits_view()
                .await
                .unwrap()
                .max_sandboxes_per_member,
            Locked {
                value: 2,
                source: Source::Database,
            }
        );
        w.settings
            .set_limits(&root, LimitsChange::default())
            .await
            .unwrap();
        assert_eq!(
            w.settings.limits().await.unwrap().max_sandboxes_per_member,
            5
        );
    }

    #[tokio::test]
    async fn reach_is_off_by_default() {
        let w = World::new();
        assert_eq!(
            w.settings.reach().await.unwrap(),
            ReachSettings {
                enabled: false,
                max_per_member: 1,
                ports: AllowedPorts::Any,
            }
        );
        let view = w.settings.reach_view().await.unwrap();
        assert_eq!(
            [
                view.enabled.source,
                view.max_per_member.source,
                view.ports.source
            ],
            [Source::Database; 3]
        );
    }

    #[tokio::test]
    async fn reach_settings_lock_per_field_like_limits() {
        let w = World::with_configured(Configured {
            reach_enabled: Some(true),
            reach_max_per_member: Some(2),
            ..Configured::default()
        });
        let root = admin_proof(&w.admin("root").await);
        let view = w.settings.reach_view().await.unwrap();
        assert_eq!(
            (view.enabled, view.max_per_member, view.ports),
            (
                Locked {
                    value: true,
                    source: Source::Config,
                },
                Locked {
                    value: 2,
                    source: Source::Config,
                },
                Locked {
                    value: AllowedPorts::Any,
                    source: Source::Database,
                },
            )
        );
        for (change, message) in [
            (
                ReachChange {
                    enabled: Some(false),
                    ..ReachChange::default()
                },
                "reach.enabled is set in config",
            ),
            (
                ReachChange {
                    max_per_member: Some(3),
                    ..ReachChange::default()
                },
                "reach.max_per_member is set in config",
            ),
        ] {
            assert_eq!(invalid(w.settings.set_reach(&root, change).await), message);
        }
        let stored = only(&["8080/tcp", "53/udp"]);
        let storing = ReachChange {
            ports: Some(stored.clone()),
            ..ReachChange::default()
        };
        w.settings.set_reach(&root, storing).await.unwrap();
        assert_eq!(
            w.settings.reach().await.unwrap(),
            ReachSettings {
                enabled: true,
                max_per_member: 2,
                ports: stored.clone(),
            }
        );

        let ports_in_config = over(
            &w,
            Configured {
                reach_ports: Some(AllowedPorts::Any),
                ..Configured::default()
            },
        );
        let view = ports_in_config.reach_view().await.unwrap();
        assert_eq!(
            (view.enabled, view.max_per_member, view.ports),
            (
                Locked {
                    value: false,
                    source: Source::Database,
                },
                Locked {
                    value: 1,
                    source: Source::Database,
                },
                Locked {
                    value: AllowedPorts::Any,
                    source: Source::Config,
                },
            )
        );
        let changing_ports = ReachChange {
            ports: Some(only(&["3000/tcp"])),
            ..ReachChange::default()
        };
        assert_eq!(
            invalid(ports_in_config.set_reach(&root, changing_ports).await),
            "reach.ports is set in config"
        );
    }

    #[tokio::test]
    async fn reach_settings_refuse_no_sandbox_per_member_no_port_and_a_port_twice() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let stored = only(&["8080/tcp", "53/udp"]);
        let storing = ReachChange {
            ports: Some(stored.clone()),
            ..ReachChange::default()
        };
        w.settings.set_reach(&root, storing).await.unwrap();
        for (change, message) in [
            (
                ReachChange {
                    max_per_member: Some(0),
                    ..ReachChange::default()
                },
                "reach.max_per_member must be at least 1",
            ),
            (
                ReachChange {
                    ports: Some(AllowedPorts::Only(Vec::new())),
                    ..ReachChange::default()
                },
                "reach.ports lists no port",
            ),
            (
                ReachChange {
                    ports: Some(only(&["8080/tcp", "53/udp", "8080/tcp"])),
                    ..ReachChange::default()
                },
                "port 8080/tcp is listed twice",
            ),
        ] {
            assert_eq!(invalid(w.settings.set_reach(&root, change).await), message);
        }
        assert_eq!(
            w.settings.reach().await.unwrap(),
            ReachSettings {
                enabled: false,
                max_per_member: 1,
                ports: stored,
            }
        );
        w.settings
            .set_reach(&root, ReachChange::default())
            .await
            .unwrap();
        assert_eq!(w.settings.reach().await.unwrap().ports, AllowedPorts::Any);
    }

    fn tunnelled(w: &World, configured: Configured) -> Settings {
        Settings::new(
            w.settings_repo.clone(),
            w.sandbox_repo.clone(),
            w.users.clone(),
            configured,
            true,
        )
    }

    fn templates(list: &[&str]) -> HostnameTemplates {
        HostnameTemplates::new(list.iter().map(|text| (*text).to_owned()).collect()).unwrap()
    }

    fn pool(text: &str) -> Ipv4Net {
        text.parse().unwrap()
    }

    #[tokio::test]
    async fn public_is_off_by_default() {
        let w = World::new();
        assert_eq!(
            w.settings.public().await.unwrap(),
            PublicSettings {
                enabled: false,
                max_per_member: 4,
                templates: templates(&[
                    "{{ user }}.{{ domain }}",
                    "{{ random(16) }}-{{ user }}.{{ domain }}"
                ]),
                private_pool: None,
            }
        );
        let view = w.settings.public_view().await.unwrap();
        assert_eq!(
            [
                view.enabled.source,
                view.max_per_member.source,
                view.templates.source,
                view.private_pool.source
            ],
            [Source::Database; 4]
        );
    }

    #[tokio::test]
    async fn public_settings_lock_per_field() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let own = templates(&["{{ sandbox }}-{{ user }}.{{ domain }}"]);
        let configured = tunnelled(
            &w,
            Configured {
                public_max_per_member: Some(2),
                public_templates: Some(own.clone()),
                ..Configured::default()
            },
        );
        let view = configured.public_view().await.unwrap();
        assert_eq!(
            (
                view.enabled,
                view.max_per_member,
                view.templates,
                view.private_pool
            ),
            (
                Locked {
                    value: false,
                    source: Source::Database,
                },
                Locked {
                    value: 2,
                    source: Source::Config,
                },
                Locked {
                    value: own.clone(),
                    source: Source::Config,
                },
                Locked {
                    value: None,
                    source: Source::Database,
                },
            )
        );
        for (change, message) in [
            (
                PublicChange {
                    max_per_member: Some(3),
                    ..PublicChange::default()
                },
                "public.max_per_member is set in config",
            ),
            (
                PublicChange {
                    templates: Some(HostnameTemplates::default()),
                    ..PublicChange::default()
                },
                "public.templates is set in config",
            ),
        ] {
            assert_eq!(invalid(configured.set_public(&root, change).await), message);
        }
        let storing = PublicChange {
            enabled: Some(true),
            private_pool: Some(pool("100.64.0.0/16")),
            ..PublicChange::default()
        };
        configured.set_public(&root, storing).await.unwrap();
        assert_eq!(
            configured.public().await.unwrap(),
            PublicSettings {
                enabled: true,
                max_per_member: 2,
                templates: own,
                private_pool: Some(pool("100.64.0.0/16")),
            }
        );
    }

    #[tokio::test]
    async fn public_enabled_and_pool_lock_when_the_config_sets_them() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let enabled_in_config = tunnelled(
            &w,
            Configured {
                public_enabled: Some(true),
                public_private_pool: Some(pool("10.99.0.0/24")),
                ..Configured::default()
            },
        );
        let view = enabled_in_config.public_view().await.unwrap();
        assert_eq!(
            (view.enabled.source, view.private_pool),
            (
                Source::Config,
                Locked {
                    value: Some(pool("10.99.0.0/24")),
                    source: Source::Config,
                }
            )
        );
        assert_eq!(view.max_per_member.value, 4);
        for (change, message) in [
            (
                PublicChange {
                    enabled: Some(false),
                    ..PublicChange::default()
                },
                "public.enabled is set in config",
            ),
            (
                PublicChange {
                    private_pool: Some(pool("100.64.0.0/16")),
                    ..PublicChange::default()
                },
                "public.private_pool is set in config",
            ),
            (
                PublicChange {
                    max_per_member: Some(0),
                    ..PublicChange::default()
                },
                "public.max_per_member must be at least 1",
            ),
        ] {
            assert_eq!(
                invalid(enabled_in_config.set_public(&root, change).await),
                message
            );
        }
    }

    #[tokio::test]
    async fn public_is_enabled_only_with_a_tunnel() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let enabling = PublicChange {
            enabled: Some(true),
            ..PublicChange::default()
        };
        assert_eq!(
            invalid(w.settings.set_public(&root, enabling.clone()).await),
            "this Corral has no tunnel; set [tunnel] in the config file first"
        );
        assert!(!w.settings.public().await.unwrap().enabled);
        assert!(!w.settings.public_view().await.unwrap().tunnel_available);
        let logs = Logs::capture();
        let disabling = PublicChange {
            enabled: Some(false),
            max_per_member: Some(6),
            ..PublicChange::default()
        };
        w.settings.set_public(&root, disabling).await.unwrap();
        assert_eq!(w.settings.public().await.unwrap().max_per_member, 6);
        let with_tunnel = tunnelled(&w, Configured::default());
        assert!(with_tunnel.public_view().await.unwrap().tunnel_available);
        with_tunnel.set_public(&root, enabling).await.unwrap();
        assert!(w.settings.public().await.unwrap().enabled);
        let changed: Vec<String> = logs
            .of("changed the settings")
            .into_iter()
            .map(|line| {
                line.split("changed the settings ")
                    .nth(1)
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(changed, ["admin=root kind=public"; 2]);
    }

    #[tokio::test]
    async fn an_allowance_overrides_the_limit_for_one_member() {
        let w = World::new();
        let root = admin_proof(&w.admin("root").await);
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        let seven = Allowance { max_sandboxes: 7 };
        let set_for = w.settings.set_allowance(&root, adam.id, Some(seven)).await;
        assert_eq!(set_for.unwrap(), adam);
        assert_eq!(w.settings.allowance(adam.id).await.unwrap(), Some(seven));
        assert_eq!(w.settings.max_sandboxes_for(adam.id).await.unwrap(), 7);
        assert_eq!(
            w.settings.max_sandboxes_for(eve.id).await.unwrap(),
            MAX_SANDBOXES
        );
        w.settings
            .set_allowance(&root, adam.id, None)
            .await
            .unwrap();
        assert_eq!(
            w.settings.max_sandboxes_for(adam.id).await.unwrap(),
            MAX_SANDBOXES
        );
        assert!(matches!(
            w.settings
                .set_allowance(&root, UserId(Uuid::new_v4()), Some(seven))
                .await,
            Err(Error::NotFound(_))
        ));
        assert_eq!(
            invalid(
                w.settings
                    .set_allowance(&root, adam.id, Some(Allowance { max_sandboxes: 0 }))
                    .await
            ),
            "allowances must be at least 1"
        );
    }

    #[tokio::test]
    async fn registries_merge_by_host_and_config_wins() {
        let w = World::with_configured(Configured {
            registries: vec![registry("ghcr.io")],
            ..Configured::default()
        });
        let root = admin_proof(&w.admin("root").await);
        assert_eq!(
            invalid(
                w.settings
                    .set_registries(&root, vec![registry("GHCR.io")])
                    .await
            ),
            "registry \"GHCR.io\" is set in config"
        );
        assert_eq!(
            invalid(
                w.settings
                    .set_registries(
                        &root,
                        vec![registry("registry.lan:5000"), registry("REGISTRY.lan:5000")],
                    )
                    .await
            ),
            "registry \"REGISTRY.lan:5000\" is listed twice"
        );
        w.settings
            .set_registries(&root, vec![registry("registry.lan:5000")])
            .await
            .unwrap();
        assert_eq!(
            w.settings
                .registries()
                .await
                .unwrap()
                .iter()
                .map(|row| (row.registry.as_str(), row.source))
                .collect::<Vec<_>>(),
            [
                ("ghcr.io", Source::Config),
                ("registry.lan:5000", Source::Database)
            ]
        );

        let later = over(
            &w,
            Configured {
                registries: vec![registry("Registry.lan:5000")],
                ..Configured::default()
            },
        );
        let view = later.registries_view().await.unwrap();
        assert_eq!(view.shadowed, ["registry.lan:5000"]);
        assert_eq!(
            view.registries
                .iter()
                .map(|row| (row.registry.as_str(), row.source))
                .collect::<Vec<_>>(),
            [("Registry.lan:5000", Source::Config)]
        );
    }
}
