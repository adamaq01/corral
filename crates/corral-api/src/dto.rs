use chrono::{DateTime, Utc};
use corral_core::app::{
    self, Allowance, AllowedPorts, Catalog, CatalogChange, CatalogDefaults, CatalogView,
    ConnectorState, ExposeHow, ImageOption, LimitsChange, LimitsView, Locked, PublicChange,
    PublicSettings, PublicView, ReachChange, ReachSettings, ReachView, RegistriesView, Registry,
    SandboxDetails, SandboxReach, SandboxView, SizePreset, Source, UserDefaults,
};
use corral_core::domain::{
    Allocation, Audience, Email, Exposure, Exposures, GroupName, Handle, HostnamePreview,
    HostnameTemplates, ImageKey, Origin, PictureUrl, Port, Repository, Resources, Role,
    SandboxName, SandboxStatus, Share, SizeKey, SshKey, SshUsername, User, UserStatus, bytes,
    cpu_millis, format_bytes, format_cpu,
};
use corral_core::ports::{EngineEvent, EventKind, Fact};
use corral_core::{Error, Result};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::state::SshEndpoint;

#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NewKey {
    pub label: String,
    pub public_key: String,
}

#[derive(Serialize, TS)]
pub(crate) struct Me {
    handle: Handle,
    email: Option<String>,
    picture: Option<PictureUrl>,
    role: Role,
    /// The identity provider they log in with.
    provider: String,
}

impl From<&User> for Me {
    fn from(user: &User) -> Self {
        Self {
            handle: user.handle.clone(),
            email: user.email.clone(),
            picture: user.picture.clone(),
            role: user.role,
            provider: user.provider().to_owned(),
        }
    }
}

#[derive(Serialize, TS)]
pub(crate) struct Choice {
    key: String,
    label: String,
}

/// Images users may name themselves, beside the catalog's.
#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NamedImages {
    /// Registries, or repository paths in one, that a named image must come from.
    registries: Vec<String>,
    /// The most a named image may take to download, its layers compressed.
    #[ts(type = "number")]
    max_bytes: u64,
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "Catalog")]
pub(crate) struct CatalogDto {
    images: Vec<Choice>,
    sizes: Vec<Choice>,
    /// Absent when users run only the catalog's images.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    named_images: Option<NamedImages>,
    /// The signed-in user's default image.
    default_image: ImageKey,
    /// The signed-in user's default size.
    default_size: SizeKey,
    /// The signed-in user picked an image or a size the catalog no longer offers, and its first
    /// stands in for it in their defaults.
    defaults_withdrawn: bool,
    max_sandboxes: usize,
    ssh: SshEndpoint,
    reach: ReachOfferDto,
    public: PublicOfferDto,
}

/// Whether members may ask for reach, and on which ports.
#[derive(Serialize, TS)]
#[ts(rename = "ReachOffer")]
pub(crate) struct ReachOfferDto {
    offered: bool,
    ports: OfferedPorts,
}

/// `"any"`, or the only ports the admin allows.
#[derive(Serialize, TS)]
#[serde(untagged)]
pub(crate) enum OfferedPorts {
    Any(#[ts(type = "\"any\"")] String),
    Only(Vec<Port>),
}

impl From<&ReachSettings> for ReachOfferDto {
    fn from(settings: &ReachSettings) -> Self {
        Self {
            offered: settings.enabled,
            ports: match &settings.ports {
                AllowedPorts::Any => OfferedPorts::Any(ANY_PORT.to_owned()),
                AllowedPorts::Only(ports) => OfferedPorts::Only(ports.clone()),
            },
        }
    }
}

/// Whether members may expose ports outside the home network.
#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "PublicOffer")]
pub(crate) struct PublicOfferDto {
    offered: bool,
}

impl From<&PublicSettings> for PublicOfferDto {
    fn from(settings: &PublicSettings) -> Self {
        Self {
            offered: settings.enabled,
        }
    }
}

impl CatalogDto {
    pub(crate) fn new(
        catalog: &Catalog,
        defaults: UserDefaults,
        max_sandboxes: usize,
        ssh: &SshEndpoint,
        reach: &ReachSettings,
        public: &PublicSettings,
    ) -> Self {
        let choice = |key: &str, label: &str| Choice {
            key: key.to_owned(),
            label: label.to_owned(),
        };
        let images: Vec<Choice> = catalog
            .offered_images()
            .map(|image| choice(image.key.as_str(), &image.label))
            .collect();
        let sizes: Vec<Choice> = catalog
            .offered_sizes()
            .map(|size| choice(size.key.as_str(), &size.label))
            .collect();
        Self {
            default_image: defaults.defaults.image,
            default_size: defaults.defaults.size,
            defaults_withdrawn: defaults.withdrawn,
            images,
            sizes,
            named_images: catalog.named_images().map(|named| NamedImages {
                registries: named.registries.clone(),
                max_bytes: named.max_bytes.get(),
            }),
            max_sandboxes,
            ssh: ssh.clone(),
            reach: reach.into(),
            public: public.into(),
        }
    }
}

#[derive(Serialize, TS)]
pub(crate) struct SandboxSsh {
    username: SshUsername,
    #[serde(flatten)]
    endpoint: SshEndpoint,
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "Sandbox")]
pub(crate) struct SandboxDto {
    name: SandboxName,
    /// A catalog image's key, or the image its owner named, written out in full.
    image: String,
    size: SizeKey,
    is_default: bool,
    #[serde(flatten)]
    status: SandboxStatus,
    ssh: SandboxSsh,
    created_at: DateTime<Utc>,
    /// Runs without the latest change to its setup, which a restart applies.
    stale_setup: bool,
    /// When `corral delete` inside it scheduled its deletion for, unless its owner cancels.
    delete_at: Option<DateTime<Utc>>,
    /// What its first start clones into its home.
    repository: Option<Repository>,
    /// Where the home network reaches it, when it asks to be.
    reach: Option<ReachDto>,
    /// What it exposes outside the home network.
    exposures: ExposuresDto,
}

impl SandboxDto {
    pub(crate) fn new(view: SandboxView, ssh: &SshEndpoint) -> Self {
        let SandboxView {
            sandbox,
            owner,
            is_default,
            status,
            stale_setup,
            reach,
            needs_connector,
        } = view;
        Self {
            ssh: SandboxSsh {
                username: SshUsername {
                    handle: owner.handle,
                    sandbox: Some(sandbox.name.clone()),
                },
                endpoint: ssh.clone(),
            },
            name: sandbox.name,
            image: sandbox.image.to_string(),
            size: sandbox.size,
            is_default,
            status,
            created_at: sandbox.created_at,
            stale_setup,
            delete_at: sandbox.delete_at,
            repository: sandbox.repository,
            reach: reach.map(ReachDto::from),
            exposures: ExposuresDto::new(&sandbox.exposures, needs_connector),
        }
    }
}

/// The ports a sandbox exposes outside the home network.
#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "Exposures")]
pub(crate) struct ExposuresDto {
    ports: Vec<ExposedPort>,
    /// Where the private network reaches it, through WARP.
    private_address: Option<String>,
    /// Runs without the connector that public reach gives every sandbox, which a restart adds.
    needs_restart: bool,
}

impl ExposuresDto {
    fn new(exposures: &Exposures, needs_restart: bool) -> Self {
        Self {
            ports: exposures.ports.iter().map(ExposedPort::from).collect(),
            private_address: exposures.private_address.map(|address| address.to_string()),
            needs_restart,
        }
    }
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct ExposedPort {
    port: Port,
    kind: ExposureKind,
    hostname: Option<String>,
    origin: Option<OriginDto>,
    /// An HTTPS origin whose certificate goes unchecked.
    insecure: bool,
    audience: Option<AudienceDto>,
    /// Who a "people" hostname is shared with besides its owner.
    share: Option<ShareDto>,
    /// Its audience changed and is not on the tunnel yet, which still lets in the one before.
    audience_pending: bool,
    /// Not set up on the tunnel yet, or not yet taken off it.
    pending: bool,
    /// Being taken off the tunnel.
    removing: bool,
}

impl From<&Exposure> for ExposedPort {
    fn from(exposure: &Exposure) -> Self {
        match exposure {
            Exposure::Hostname {
                port,
                origin,
                audience,
                hostname,
                pending,
                audience_pending,
                removing,
            } => Self {
                port: *port,
                kind: ExposureKind::Hostname,
                hostname: Some(hostname.to_string()),
                origin: Some(match origin {
                    Origin::Http => OriginDto::Http,
                    Origin::Https { .. } => OriginDto::Https,
                }),
                insecure: matches!(origin, Origin::Https { insecure: true }),
                audience: Some(match audience {
                    Audience::OnlyMe => AudienceDto::OnlyMe,
                    Audience::People(_) => AudienceDto::People,
                    Audience::Anyone => AudienceDto::Anyone,
                }),
                share: match audience {
                    Audience::People(share) => Some(ShareDto::from(share)),
                    Audience::OnlyMe | Audience::Anyone => None,
                },
                audience_pending: *audience_pending,
                pending: *pending || *removing,
                removing: *removing,
            },
            Exposure::Private {
                port,
                pending,
                removing,
            } => Self {
                port: *port,
                kind: ExposureKind::Private,
                hostname: None,
                origin: None,
                insecure: false,
                audience: None,
                share: None,
                audience_pending: false,
                pending: *pending || *removing,
                removing: *removing,
            },
        }
    }
}

/// At a public hostname, or at the sandbox's private address.
#[derive(Clone, Copy, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ExposureKind {
    Hostname,
    Private,
}

/// What a public hostname's port speaks.
#[derive(Clone, Copy, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(rename = "Origin")]
pub(crate) enum OriginDto {
    Http,
    Https,
}

/// Who may open a public hostname: its owner, by the email address of their account; its owner
/// and the people it is shared with; or anyone.
#[derive(Clone, Copy, Serialize, Deserialize, TS)]
#[serde(rename_all = "kebab-case")]
#[ts(rename = "Audience")]
pub(crate) enum AudienceDto {
    OnlyMe,
    People,
    Anyone,
}

/// Who a "people" hostname is shared with besides its owner: email addresses, groups of the
/// identity provider, and members by handle.
#[derive(Default, Serialize, Deserialize, TS)]
#[ts(rename = "Share")]
pub(crate) struct ShareDto {
    emails: Vec<String>,
    groups: Vec<String>,
    members: Vec<String>,
}

impl From<&Share> for ShareDto {
    fn from(share: &Share) -> Self {
        Self {
            emails: share.emails().iter().map(ToString::to_string).collect(),
            groups: share.groups().iter().map(ToString::to_string).collect(),
            members: share.members().iter().map(ToString::to_string).collect(),
        }
    }
}

/// The audience as `audience` and `share` say, which only "people" takes.
fn audience_of(audience: AudienceDto, share: Option<ShareDto>) -> Result<Audience> {
    match (audience, share) {
        (AudienceDto::People, share) => {
            let share = share.unwrap_or_default();
            Ok(Audience::People(Share::new(
                share
                    .emails
                    .iter()
                    .map(|email| Email::parse(email))
                    .collect::<Result<_>>()?,
                share
                    .groups
                    .iter()
                    .map(|group| GroupName::parse(group))
                    .collect::<Result<_>>()?,
                share
                    .members
                    .iter()
                    .map(|member| Handle::parse(member))
                    .collect::<Result<_>>()?,
            )?))
        }
        (AudienceDto::OnlyMe, None) => Ok(Audience::OnlyMe),
        (AudienceDto::Anyone, None) => Ok(Audience::Anyone),
        (AudienceDto::OnlyMe | AudienceDto::Anyone, Some(_)) => Err(Error::Invalid(
            "only the \"people\" audience takes a share".to_owned(),
        )),
    }
}

/// Who may open a public hostname from now on.
#[derive(Deserialize, TS)]
pub(crate) struct AudienceChange {
    audience: AudienceDto,
    #[ts(optional)]
    share: Option<ShareDto>,
}

impl AudienceChange {
    pub(crate) fn parse(self) -> Result<Audience> {
        audience_of(self.audience, self.share)
    }
}

/// A port to expose: at a public hostname, over HTTP to "Only me" unless it says otherwise, or
/// at the sandbox's private address.
#[derive(Deserialize, TS)]
pub(crate) struct ExposeChange {
    port: Port,
    kind: ExposureKind,
    #[ts(optional)]
    origin: Option<OriginDto>,
    /// For an HTTPS origin whose certificate is self-signed.
    #[ts(optional)]
    insecure: Option<bool>,
    #[ts(optional)]
    audience: Option<AudienceDto>,
    #[ts(optional)]
    share: Option<ShareDto>,
}

impl ExposeChange {
    pub(crate) fn parse(self) -> Result<(Port, ExposeHow)> {
        let how = match self.kind {
            ExposureKind::Private => {
                if self.origin.is_some()
                    || self.insecure.is_some()
                    || self.audience.is_some()
                    || self.share.is_some()
                {
                    return Err(Error::Invalid(
                        "a private port takes no origin, insecure or audience".to_owned(),
                    ));
                }
                ExposeHow::Private
            }
            ExposureKind::Hostname => {
                let insecure = self.insecure.unwrap_or(false);
                let origin = match self.origin.unwrap_or(OriginDto::Http) {
                    OriginDto::Https => Origin::Https { insecure },
                    OriginDto::Http if insecure => {
                        return Err(Error::Invalid("insecure is for an https origin".to_owned()));
                    }
                    OriginDto::Http => Origin::Http,
                };
                let audience =
                    audience_of(self.audience.unwrap_or(AudienceDto::OnlyMe), self.share)?;
                ExposeHow::Hostname { origin, audience }
            }
        };
        Ok((self.port, how))
    }
}

/// A port in a path, written such as `8080-tcp`.
pub(crate) struct PathPort(pub Port);

impl<'de> Deserialize<'de> for PathPort {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Port::parse(&text.replacen('-', "/", 1))
            .map(Self)
            .map_err(|_| {
                D::Error::custom(format!("port {text:?} must be written such as 8080-tcp"))
            })
    }
}

/// What the connector beside a sandbox runs.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConnectorDto {
    token: Option<String>,
    private_address: Option<String>,
    ingress_version: u64,
}

impl From<ConnectorState> for ConnectorDto {
    fn from(state: ConnectorState) -> Self {
        Self {
            token: state.token.map(|token| token.expose().to_owned()),
            private_address: state.private_address.map(|address| address.to_string()),
            ingress_version: state.version,
        }
    }
}

/// The ports a sandbox asks to be reached on, and the address and ports the platform has in force.
#[derive(Serialize, TS)]
#[ts(rename = "Reach")]
pub(crate) struct ReachDto {
    /// What its next start applies; `null` once removed, while the reach in force lasts until then.
    requested: Option<Vec<Port>>,
    /// The ports the home network reaches it on now.
    ports: Vec<Port>,
    address: Option<String>,
    /// Asked for, with no address yet.
    pending: bool,
    /// Runs without the latest change to its reach, which a restart applies.
    stale: bool,
}

impl From<SandboxReach> for ReachDto {
    fn from(reach: SandboxReach) -> Self {
        let requested = reach.requested.map(|request| request.ports().to_vec());
        let (address, ports) = match reach.reached {
            Some(reached) => (reached.address.map(|a| a.to_string()), reached.ports),
            None => (None, Vec::new()),
        };
        Self {
            pending: requested.is_some() && address.is_none(),
            requested,
            ports,
            address,
            stale: reach.stale,
        }
    }
}

#[derive(Serialize, TS)]
pub(crate) struct Owner {
    handle: Handle,
    picture: Option<PictureUrl>,
}

#[derive(Serialize, TS)]
pub(crate) struct OwnedSandbox {
    owner: Owner,
    #[serde(flatten)]
    sandbox: SandboxDto,
}

impl OwnedSandbox {
    pub(crate) fn new(view: SandboxView, ssh: &SshEndpoint) -> Self {
        Self {
            owner: Owner {
                handle: view.owner.handle.clone(),
                picture: view.owner.picture.clone(),
            },
            sandbox: SandboxDto::new(view, ssh),
        }
    }
}

/// A sandbox with what its engine reports about how it runs, for admins.
#[derive(Serialize, TS)]
#[ts(rename = "SandboxDetails")]
pub(crate) struct SandboxDetailsDto {
    sandbox: OwnedSandbox,
    facts: Vec<FactDto>,
    /// The most recent first.
    events: Vec<EngineEventDto>,
}

impl SandboxDetailsDto {
    pub(crate) fn new(details: SandboxDetails, ssh: &SshEndpoint) -> Self {
        let SandboxDetails { view, inspection } = details;
        Self {
            sandbox: OwnedSandbox::new(view, ssh),
            facts: inspection.facts.into_iter().map(FactDto::from).collect(),
            events: inspection
                .events
                .into_iter()
                .map(EngineEventDto::from)
                .collect(),
        }
    }
}

#[derive(Serialize, TS)]
#[ts(rename = "Fact")]
pub(crate) struct FactDto {
    label: String,
    /// Null for what does not exist right now, such as the pod of a sleeping sandbox.
    value: Option<String>,
}

impl From<Fact> for FactDto {
    fn from(fact: Fact) -> Self {
        Self {
            label: fact.label,
            value: fact.value,
        }
    }
}

#[derive(Serialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(rename = "EventKind")]
pub(crate) enum EventKindDto {
    Normal,
    Warning,
}

#[derive(Serialize, TS)]
#[ts(rename = "EngineEvent")]
pub(crate) struct EngineEventDto {
    at: Option<DateTime<Utc>>,
    kind: EventKindDto,
    /// What the event is about, such as `Pod sbx-0123456789ab`.
    object: String,
    reason: String,
    message: String,
}

impl From<EngineEvent> for EngineEventDto {
    fn from(event: EngineEvent) -> Self {
        Self {
            at: event.at,
            kind: match event.kind {
                EventKind::Normal => EventKindDto::Normal,
                EventKind::Warning => EventKindDto::Warning,
            },
            object: event.object,
            reason: event.reason,
            message: event.message,
        }
    }
}

#[derive(Serialize, TS)]
pub(crate) struct Wake {
    pub ready: bool,
}

/// What `corral delete` sends: the sandbox's name, typed to confirm.
#[derive(Deserialize, TS)]
pub(crate) struct ConfirmDeletion {
    pub confirm: String,
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScheduledDeletion {
    pub delete_at: DateTime<Utc>,
}

/// Whether `corral delete` inside the user's sandboxes may schedule their deletion.
#[derive(Serialize, Deserialize, TS)]
pub(crate) struct DeleteFromInside {
    pub enabled: bool,
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "SshKey")]
pub(crate) struct KeyDto {
    id: Uuid,
    label: String,
    public_key: String,
    fingerprint: String,
    created_at: DateTime<Utc>,
}

impl From<SshKey> for KeyDto {
    fn from(key: SshKey) -> Self {
        Self {
            id: key.id,
            label: key.label,
            fingerprint: key.public_key.fingerprint().to_owned(),
            public_key: key.public_key.as_str().to_owned(),
            created_at: key.created_at,
        }
    }
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "User")]
pub(crate) struct UserDto {
    id: Uuid,
    handle: Handle,
    email: Option<String>,
    picture: Option<PictureUrl>,
    role: Role,
    status: UserStatus,
    created_at: DateTime<Utc>,
    /// The identity provider they log in with.
    provider: String,
    /// Who the provider says they are, in the provider's own terms.
    subject: String,
    /// How many sandboxes they may have in place of the limit.
    allowance: Option<AllowanceDto>,
    /// What names their public hostnames in place of the settings' templates.
    hostname_templates: Option<Vec<String>>,
}

impl UserDto {
    pub(crate) fn new(user: User, allowance: Option<Allowance>) -> Self {
        Self {
            id: user.id.0,
            provider: user.provider().to_owned(),
            subject: user.subject_in_provider().to_owned(),
            role: user.role,
            handle: user.handle,
            email: user.email,
            picture: user.picture,
            status: user.status,
            created_at: user.created_at,
            allowance: allowance.map(AllowanceDto::from),
            hostname_templates: user.hostname_templates.map(Vec::from),
        }
    }
}

/// How many sandboxes one member may have, in place of the limit.
#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "Allowance")]
pub(crate) struct AllowanceDto {
    max_sandboxes: usize,
}

impl From<Allowance> for AllowanceDto {
    fn from(allowance: Allowance) -> Self {
        Self {
            max_sandboxes: allowance.max_sandboxes,
        }
    }
}

/// A member's allowance, or `null` for the limit.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AllowanceChange {
    max_sandboxes: Option<usize>,
}

/// A member's own hostname templates, or `null` for the settings'.
#[derive(Deserialize, TS)]
pub(crate) struct HostnameTemplatesChange {
    templates: Option<Vec<String>>,
}

impl TryFrom<HostnameTemplatesChange> for Option<HostnameTemplates> {
    type Error = Error;

    fn try_from(change: HostnameTemplatesChange) -> Result<Self> {
        change.templates.map(HostnameTemplates::new).transpose()
    }
}

/// Hostname templates to preview for a member, or with `null` for the admin asking.
#[derive(Deserialize, TS)]
pub(crate) struct HostnamePreviewRequest {
    pub(crate) templates: Vec<String>,
    pub(crate) user: Option<Handle>,
}

/// What each template gives on its own, in the order asked.
#[derive(Serialize, TS)]
#[ts(rename = "HostnamePreviews")]
pub(crate) struct HostnamePreviewsDto {
    previews: Vec<HostnamePreviewDto>,
}

/// The hostname a template gives, or the sentence that refuses it.
#[derive(Serialize, TS)]
#[ts(rename = "HostnamePreview")]
pub(crate) struct HostnamePreviewDto {
    template: String,
    hostname: Option<String>,
    refusal: Option<String>,
}

impl From<Vec<HostnamePreview>> for HostnamePreviewsDto {
    fn from(previews: Vec<HostnamePreview>) -> Self {
        Self {
            previews: previews
                .into_iter()
                .map(|preview| {
                    let (hostname, refusal) = match preview.hostname {
                        Ok(hostname) => (Some(hostname.to_string()), None),
                        Err(refusal) => (None, Some(refusal)),
                    };
                    HostnamePreviewDto {
                        template: preview.template,
                        hostname,
                        refusal,
                    }
                })
                .collect(),
        }
    }
}

impl From<AllowanceChange> for Option<Allowance> {
    fn from(change: AllowanceChange) -> Self {
        change
            .max_sandboxes
            .map(|max_sandboxes| Allowance { max_sandboxes })
    }
}

/// The catalog the config and the database make together, for the admin.
#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CatalogSettings {
    images: Vec<ImageSetting>,
    sizes: Vec<SizeSetting>,
    named_images: Option<NamedImagesSetting>,
    named_images_source: Source,
    default_image: ImageKey,
    default_size: SizeKey,
    defaults_source: Source,
    /// The saved defaults name an image or a size the catalog does not offer, and its first
    /// stands in.
    defaults_fell_back: bool,
    /// Saved entries whose keys the config also sets, so the catalog resolves the config's.
    shadowed_images: Vec<ImageKey>,
    shadowed_sizes: Vec<SizeKey>,
}

impl From<CatalogView> for CatalogSettings {
    fn from(view: CatalogView) -> Self {
        let CatalogView {
            catalog,
            defaults,
            defaults_fell_back,
            named_images,
            shadowed_images,
            shadowed_sizes,
        } = view;
        Self {
            images: catalog.images().iter().map(ImageSetting::from).collect(),
            sizes: catalog.sizes().iter().map(SizeSetting::from).collect(),
            named_images: named_images.value.as_ref().map(NamedImagesSetting::from),
            named_images_source: named_images.source,
            default_image: defaults.value.image,
            default_size: defaults.value.size,
            defaults_source: defaults.source,
            defaults_fell_back,
            shadowed_images,
            shadowed_sizes,
        }
    }
}

#[derive(Serialize, TS)]
pub(crate) struct ImageSetting {
    #[serde(flatten)]
    #[ts(flatten)]
    image: ImageChange,
    source: Source,
}

impl From<&ImageOption> for ImageSetting {
    fn from(image: &ImageOption) -> Self {
        Self {
            image: ImageChange {
                key: image.key.clone(),
                label: image.label.clone(),
                reference: image.reference.clone(),
                description: image.description.clone(),
                enabled: image.enabled,
            },
            source: image.source,
        }
    }
}

#[derive(Serialize, TS)]
pub(crate) struct SizeSetting {
    #[serde(flatten)]
    #[ts(flatten)]
    size: SizeChange,
    source: Source,
}

impl From<&SizePreset> for SizeSetting {
    fn from(size: &SizePreset) -> Self {
        let Resources {
            cpu_millis,
            memory_bytes,
            home_bytes,
        } = size.resources;
        Self {
            size: SizeChange {
                key: size.key.clone(),
                label: size.label.clone(),
                cpu_request: format_cpu(cpu_millis.request()),
                cpu_limit: format_cpu(cpu_millis.limit()),
                memory_request: format_bytes(memory_bytes.request()),
                memory_limit: format_bytes(memory_bytes.limit()),
                home_size: format_bytes(home_bytes.get()),
                enabled: size.enabled,
            },
            source: size.source,
        }
    }
}

/// Images members may name themselves, beside the catalog's.
#[derive(Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NamedImagesSetting {
    /// Registries, or repository paths in one, that a named image must come from.
    registries: Vec<String>,
    /// The most a named image may take to download, its layers compressed, such as `2Gi`.
    max_size: String,
}

impl From<&app::NamedImages> for NamedImagesSetting {
    fn from(named: &app::NamedImages) -> Self {
        Self {
            registries: named.registries.clone(),
            max_size: format_bytes(named.max_bytes.get()),
        }
    }
}

impl TryFrom<NamedImagesSetting> for app::NamedImages {
    type Error = Error;

    fn try_from(setting: NamedImagesSetting) -> Result<Self> {
        Ok(Self {
            max_bytes: bytes(&setting.max_size)?,
            registries: setting.registries,
        })
    }
}

/// The database part of the catalog, which replaces what the admin saved before.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "CatalogChange")]
pub(crate) struct CatalogChangeDto {
    #[ts(inline)]
    images: Vec<ImageChange>,
    #[ts(inline)]
    sizes: Vec<SizeChange>,
    #[ts(inline)]
    defaults: Option<DefaultsChange>,
    named_images: Option<NamedImagesSetting>,
}

impl TryFrom<CatalogChangeDto> for CatalogChange {
    type Error = Error;

    fn try_from(change: CatalogChangeDto) -> Result<Self> {
        Ok(Self {
            images: change.images.into_iter().map(ImageOption::from).collect(),
            sizes: change
                .sizes
                .into_iter()
                .map(SizePreset::try_from)
                .collect::<Result<_>>()?,
            defaults: change.defaults.map(CatalogDefaults::from),
            named_images: change
                .named_images
                .map(app::NamedImages::try_from)
                .transpose()?,
        })
    }
}

#[derive(Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
struct ImageChange {
    key: ImageKey,
    label: String,
    reference: String,
    description: String,
    enabled: bool,
}

impl From<ImageChange> for ImageOption {
    fn from(image: ImageChange) -> Self {
        Self {
            key: image.key,
            label: image.label,
            reference: image.reference,
            description: image.description,
            enabled: image.enabled,
            source: Source::Database,
        }
    }
}

/// Quantities are Kubernetes-style: CPU such as `2`, `1.5` or `500m`, bytes such as `4Gi`.
#[derive(Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
struct SizeChange {
    key: SizeKey,
    label: String,
    cpu_request: String,
    cpu_limit: String,
    memory_request: String,
    memory_limit: String,
    home_size: String,
    enabled: bool,
}

impl SizeChange {
    fn resources(&self) -> Result<Resources> {
        Ok(Resources {
            cpu_millis: Allocation::new(
                cpu_millis(&self.cpu_request)?.get(),
                cpu_millis(&self.cpu_limit)?.get(),
            )?,
            memory_bytes: Allocation::new(
                bytes(&self.memory_request)?.get(),
                bytes(&self.memory_limit)?.get(),
            )?,
            home_bytes: bytes(&self.home_size)?,
        })
    }
}

impl TryFrom<SizeChange> for SizePreset {
    type Error = Error;

    fn try_from(size: SizeChange) -> Result<Self> {
        let resources = size.resources().map_err(|error| match error {
            Error::Invalid(message) => Error::Invalid(format!("size \"{}\": {message}", size.key)),
            other => other,
        })?;
        Ok(Self {
            key: size.key,
            label: size.label,
            resources,
            enabled: size.enabled,
            source: Source::Database,
        })
    }
}

#[derive(Deserialize, TS)]
struct DefaultsChange {
    image: ImageKey,
    size: SizeKey,
}

impl From<DefaultsChange> for CatalogDefaults {
    fn from(defaults: DefaultsChange) -> Self {
        Self {
            image: defaults.image,
            size: defaults.size,
        }
    }
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LimitsSettings {
    max_sandboxes_per_member: LockedNumber,
    max_running: LockedNumber,
}

impl From<LimitsView> for LimitsSettings {
    fn from(view: LimitsView) -> Self {
        Self {
            max_sandboxes_per_member: view.max_sandboxes_per_member.into(),
            max_running: view.max_running.into(),
        }
    }
}

/// A value and who owns it: the admin changes only what the database owns.
#[derive(Serialize, TS)]
pub(crate) struct LockedNumber {
    value: usize,
    source: Source,
}

impl From<Locked<usize>> for LockedNumber {
    fn from(locked: Locked<usize>) -> Self {
        Self {
            value: locked.value,
            source: locked.source,
        }
    }
}

/// The database part of the limits; `null` leaves the built-in default.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "LimitsChange")]
pub(crate) struct LimitsChangeDto {
    max_sandboxes_per_member: Option<usize>,
    max_running: Option<usize>,
}

impl From<LimitsChangeDto> for LimitsChange {
    fn from(change: LimitsChangeDto) -> Self {
        Self {
            max_sandboxes_per_member: change.max_sandboxes_per_member,
            max_running: change.max_running,
        }
    }
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "ReachSettings")]
pub(crate) struct ReachSettingsDto {
    enabled: LockedBool,
    max_per_member: LockedNumber,
    ports: LockedPorts,
}

impl From<ReachView> for ReachSettingsDto {
    fn from(view: ReachView) -> Self {
        Self {
            enabled: LockedBool {
                value: view.enabled.value,
                source: view.enabled.source,
            },
            max_per_member: view.max_per_member.into(),
            ports: LockedPorts {
                value: AllowedPortsDto::from(view.ports.value),
                source: view.ports.source,
            },
        }
    }
}

/// A value and who owns it: the admin changes only what the database owns.
#[derive(Serialize, TS)]
pub(crate) struct LockedBool {
    value: bool,
    source: Source,
}

/// Ports and who owns them: the admin changes only what the database owns.
#[derive(Serialize, TS)]
pub(crate) struct LockedPorts {
    value: AllowedPortsDto,
    source: Source,
}

/// `"any"`, or the ports allowed as the config writes them, such as `["8080/tcp", "53/udp"]`.
#[derive(Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(rename = "AllowedPorts")]
pub(crate) enum AllowedPortsDto {
    Word(#[ts(type = "\"any\"")] String),
    List(Vec<String>),
}

const ANY_PORT: &str = "any";

impl From<AllowedPorts> for AllowedPortsDto {
    fn from(ports: AllowedPorts) -> Self {
        match ports {
            AllowedPorts::Any => Self::Word(ANY_PORT.to_owned()),
            AllowedPorts::Only(ports) => {
                Self::List(ports.iter().map(ToString::to_string).collect())
            }
        }
    }
}

impl TryFrom<AllowedPortsDto> for AllowedPorts {
    type Error = Error;

    fn try_from(written: AllowedPortsDto) -> Result<Self> {
        match written {
            AllowedPortsDto::Word(word) if word == ANY_PORT => Ok(Self::Any),
            AllowedPortsDto::Word(word) => Err(Error::Invalid(format!(
                "ports is \"any\" or a list such as [\"8080/tcp\"], not {word:?}"
            ))),
            AllowedPortsDto::List(ports) => Ok(Self::Only(
                ports
                    .iter()
                    .map(|port| Port::parse(port))
                    .collect::<Result<_>>()?,
            )),
        }
    }
}

/// The database part of the reach settings; `null` leaves the built-in default.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "ReachSettingsChange")]
pub(crate) struct ReachSettingsChangeDto {
    enabled: Option<bool>,
    max_per_member: Option<usize>,
    ports: Option<AllowedPortsDto>,
}

impl TryFrom<ReachSettingsChangeDto> for ReachChange {
    type Error = Error;

    fn try_from(change: ReachSettingsChangeDto) -> Result<Self> {
        Ok(Self {
            enabled: change.enabled,
            max_per_member: change.max_per_member,
            ports: change.ports.map(AllowedPorts::try_from).transpose()?,
        })
    }
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "PublicSettings")]
pub(crate) struct PublicSettingsDto {
    /// The config sets a tunnel, which turning exposing on needs.
    tunnel_available: bool,
    enabled: LockedBool,
    max_per_member: LockedNumber,
    templates: LockedTemplates,
}

impl From<PublicView> for PublicSettingsDto {
    fn from(view: PublicView) -> Self {
        Self {
            tunnel_available: view.tunnel_available,
            enabled: LockedBool {
                value: view.enabled.value,
                source: view.enabled.source,
            },
            max_per_member: view.max_per_member.into(),
            templates: LockedTemplates {
                value: view.templates.value.into(),
                source: view.templates.source,
            },
        }
    }
}

/// Hostname templates and who owns them: the admin changes only what the database owns.
#[derive(Serialize, TS)]
pub(crate) struct LockedTemplates {
    value: Vec<String>,
    source: Source,
}

/// The database part of the public settings; `null` leaves the built-in default.
#[derive(Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "PublicSettingsChange")]
pub(crate) struct PublicSettingsChangeDto {
    enabled: Option<bool>,
    max_per_member: Option<usize>,
    templates: Option<Vec<String>>,
}

impl TryFrom<PublicSettingsChangeDto> for PublicChange {
    type Error = Error;

    fn try_from(change: PublicSettingsChangeDto) -> Result<Self> {
        Ok(Self {
            enabled: change.enabled,
            max_per_member: change.max_per_member,
            templates: change.templates.map(HostnameTemplates::new).transpose()?,
        })
    }
}

#[derive(Serialize, TS)]
pub(crate) struct RegistriesSettings {
    registries: Vec<RegistrySetting>,
    /// Hosts of saved registries the config also sets.
    shadowed: Vec<String>,
}

impl RegistriesSettings {
    pub(crate) fn new(view: RegistriesView, password_present: &dyn Fn(&str) -> bool) -> Self {
        Self {
            registries: view
                .registries
                .into_iter()
                .map(|registry| RegistrySetting {
                    password_set: registry
                        .password_env
                        .as_deref()
                        .is_some_and(password_present),
                    source: registry.source,
                    registry: registry.into(),
                })
                .collect(),
            shadowed: view.shadowed,
        }
    }
}

#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RegistrySetting {
    #[serde(flatten)]
    #[ts(flatten)]
    registry: RegistryChangeDto,
    source: Source,
    /// Whether the password variable is set where Corral runs.
    password_set: bool,
}

/// A registry as the admin saves it. The password stays in the environment variable it names.
#[derive(Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "RegistryChange")]
pub(crate) struct RegistryChangeDto {
    /// The registry's host, with its port if it has one, such as `registry.example.lan:5000`.
    registry: String,
    username: Option<String>,
    password_env: Option<String>,
    /// Whether Corral reads image sizes from it over plain HTTP.
    plain_http: bool,
}

impl From<Registry> for RegistryChangeDto {
    fn from(registry: Registry) -> Self {
        Self {
            registry: registry.registry,
            username: registry.username,
            password_env: registry.password_env,
            plain_http: registry.plain_http,
        }
    }
}

impl From<RegistryChangeDto> for Registry {
    fn from(change: RegistryChangeDto) -> Self {
        Self {
            registry: change.registry,
            username: change.username,
            password_env: change.password_env,
            plain_http: change.plain_http,
            source: Source::Database,
        }
    }
}
