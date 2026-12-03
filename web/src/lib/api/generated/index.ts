// Generated from the Rust API types by ts-rs. Do not edit: regenerate with
// CORRAL_WRITE_TYPES=1 cargo test -p corral-server web_types

/**
 * How many sandboxes one member may have, in place of the limit.
 */
export type Allowance = { maxSandboxes: number, };

/**
 * A member's allowance, or `null` for the limit.
 */
export type AllowanceChange = { maxSandboxes: number | null, };

/**
 * `"any"`, or the ports allowed as the config writes them, such as `["8080/tcp", "53/udp"]`.
 */
export type AllowedPorts = "any" | Array<string>;

/**
 * An entry attached to a sandbox, with the value it has there in place of its own, if any.
 */
export type AttachedEntry = { entry: SetupEntry, override: StoredValue | null, };

/**
 * Who may open a public hostname: its owner, by the email address of their account; its owner
 * and the people it is shared with; or anyone.
 */
export type Audience = "only-me" | "people" | "anyone";

/**
 * Who may open a public hostname from now on.
 */
export type AudienceChange = { audience: Audience, share?: Share, };

export type Catalog = { images: Array<Choice>, sizes: Array<Choice>,
/**
 * Absent when users run only the catalog's images.
 */
namedImages?: NamedImages,
/**
 * The signed-in user's default image.
 */
defaultImage: ImageKey,
/**
 * The signed-in user's default size.
 */
defaultSize: SizeKey,
/**
 * The signed-in user picked an image or a size the catalog no longer offers, and its first
 * stands in for it in their defaults.
 */
defaultsWithdrawn: boolean, maxSandboxes: number, ssh: SshEndpoint, reach: ReachOffer, public: PublicOffer, };

/**
 * The database part of the catalog, which replaces what the admin saved before.
 */
export type CatalogChange = { images: Array<{ key: ImageKey, label: string, reference: string, description: string, enabled: boolean, }>, sizes: Array<{ key: SizeKey, label: string, cpuRequest: string, cpuLimit: string, memoryRequest: string, memoryLimit: string, homeSize: string, enabled: boolean, }>, defaults: { image: ImageKey, size: SizeKey, } | null, namedImages: NamedImagesSetting | null, };

/**
 * The catalog the config and the database make together, for the admin.
 */
export type CatalogSettings = { images: Array<ImageSetting>, sizes: Array<SizeSetting>, namedImages: NamedImagesSetting | null, namedImagesSource: Source, defaultImage: ImageKey, defaultSize: SizeKey, defaultsSource: Source,
/**
 * The saved defaults name an image or a size the catalog does not offer, and its first
 * stands in.
 */
defaultsFellBack: boolean,
/**
 * Saved entries whose keys the config also sets, so the catalog resolves the config's.
 */
shadowedImages: Array<ImageKey>, shadowedSizes: Array<SizeKey>, };

export type Choice = { key: string, label: string, };

/**
 * What `corral delete` sends: the sandbox's name, typed to confirm.
 */
export type ConfirmDeletion = { confirm: string, };

/**
 * Without an image or a size, the owner's default. An image reference names an image of the
 * owner's choosing in place of a catalog image, where the catalog lets users name images.
 */
export type CreateSandbox = { name: SandboxName, image?: ImageKey, imageReference?: string, size?: SizeKey,
/**
 * The setup entries to attach in place of those that apply to new sandboxes.
 */
setup?: Array<EntryId>,
/**
 * What its first start clones into its home.
 */
repository?: Repository,
/**
 * The ports to reach it on from the home network.
 */
reach?: ReachRequest, };

/**
 * Whether `corral delete` inside the user's sandboxes may schedule their deletion.
 */
export type DeleteFromInside = { enabled: boolean, };

export type EngineEvent = { at: string | null, kind: EventKind,
/**
 * What the event is about, such as `Pod sbx-0123456789ab`.
 */
object: string, reason: string, message: string, };

/**
 * What an entry becomes, its attachments and overrides kept, and its value when given;
 * without one, the value stays.
 */
export type EntryChange = { kind: EntryKind, target: string, secret: boolean, template: boolean, executable: boolean, applyToNew: boolean, value?: ValueInput, };

export type EntryId = string;

export type EntryKind = "variable" | "file";

/**
 * An entry's attachment to one sandbox.
 */
export type EntryUse = { sandbox: SandboxName,
/**
 * Whether the sandbox has a value of its own in place of the entry's.
 */
overridden: boolean,
/**
 * For a template: the variables it refers to there that are not attached to the sandbox,
 * which keep the sandbox from starting.
 */
unresolved: Array<VariableName>, };

/**
 * What every error answers with.
 */
export type ErrorBody = { error: string, };

export type EventKind = "normal" | "warning";

/**
 * A port to expose: at a public hostname, over HTTP to "Only me" unless it says otherwise, or
 * at the sandbox's private address.
 */
export type ExposeChange = { port: Port, kind: ExposureKind, origin?: Origin,
/**
 * For an HTTPS origin whose certificate is self-signed.
 */
insecure?: boolean, audience?: Audience, share?: Share, };

export type ExposedPort = { port: Port, kind: ExposureKind, hostname: string | null, origin: Origin | null,
/**
 * An HTTPS origin whose certificate goes unchecked.
 */
insecure: boolean, audience: Audience | null,
/**
 * Who a "people" hostname is shared with besides its owner.
 */
share: Share | null,
/**
 * Its audience changed and is not on the tunnel yet, which still lets in the one before.
 */
audiencePending: boolean,
/**
 * Not set up on the tunnel yet, or not yet taken off it.
 */
pending: boolean,
/**
 * Being taken off the tunnel.
 */
removing: boolean, };

/**
 * At a public hostname, or at the sandbox's private address.
 */
export type ExposureKind = "hostname" | "private";

/**
 * The ports a sandbox exposes outside the home network.
 */
export type Exposures = { ports: Array<ExposedPort>,
/**
 * Where the private network reaches it, through WARP.
 */
privateAddress: string | null,
/**
 * Runs without the connector that public reach gives every sandbox, which a restart adds.
 */
needsRestart: boolean, };

/**
 * The most bytes a setup file may hold.
 */
export const FILE_LIMIT = 262144;

export type Fact = { label: string,
/**
 * Null for what does not exist right now, such as the pod of a sleeping sandbox.
 */
value: string | null, };

export type Handle = string;

/**
 * The hostname a template gives, or the sentence that refuses it.
 */
export type HostnamePreview = { template: string, hostname: string | null, refusal: string | null, };

/**
 * Hostname templates to preview for a member, or with `null` for the admin asking.
 */
export type HostnamePreviewRequest = { templates: Array<string>, user: Handle | null, };

/**
 * What each template gives on its own, in the order asked.
 */
export type HostnamePreviews = { previews: Array<HostnamePreview>, };

/**
 * A member's own hostname templates, or `null` for the settings'.
 */
export type HostnameTemplatesChange = { templates: Array<string> | null, };

export type ImageKey = string;

export type ImageSetting = { source: Source, key: ImageKey, label: string, reference: string, description: string, enabled: boolean, };

/**
 * The database part of the limits; `null` leaves the built-in default.
 */
export type LimitsChange = { maxSandboxesPerMember: number | null, maxRunning: number | null, };

export type LimitsSettings = { maxSandboxesPerMember: LockedNumber, maxRunning: LockedNumber, };

export type LocalAccount = { username: Handle, role: Role, createdAt: string,
/**
 * Whether the admin asking signs in with this account.
 */
yours: boolean, };

/**
 * A value and who owns it: the admin changes only what the database owns.
 */
export type LockedBool = { value: boolean, source: Source, };

/**
 * A value and who owns it: the admin changes only what the database owns.
 */
export type LockedNumber = { value: number, source: Source, };

/**
 * Ports and who owns them: the admin changes only what the database owns.
 */
export type LockedPorts = { value: AllowedPorts, source: Source, };

/**
 * Hostname templates and who owns them: the admin changes only what the database owns.
 */
export type LockedTemplates = { value: Array<string>, source: Source, };

export type LoginKind = "redirect" | "password";

/**
 * The fewest characters a local account's password may have.
 */
export const MIN_PASSWORD_CHARS = 12;

export type Me = { handle: Handle, email: string | null, picture: PictureUrl | null, role: Role,
/**
 * The identity provider they log in with.
 */
provider: string, };

/**
 * Images users may name themselves, beside the catalog's.
 */
export type NamedImages = {
/**
 * Registries, or repository paths in one, that a named image must come from.
 */
registries: Array<string>,
/**
 * The most a named image may take to download, its layers compressed.
 */
maxBytes: number, };

/**
 * Images members may name themselves, beside the catalog's.
 */
export type NamedImagesSetting = {
/**
 * Registries, or repository paths in one, that a named image must come from.
 */
registries: Array<string>,
/**
 * The most a named image may take to download, its layers compressed, such as `2Gi`.
 */
maxSize: string, };

export type NewAccount = { username: Handle, password: string, role: Role, };

/**
 * A new variable, `NAME=value` in each session, or a file at a path inside the home.
 */
export type NewEntry = { kind: EntryKind,
/**
 * The variable's name, or the file's path relative to the home, which may start with `~/`.
 */
target: string, secret: boolean, template?: boolean, executable?: boolean, applyToNew: boolean, value: ValueInput, };

export type NewKey = { label: string, publicKey: string, };

export type NewPassword = { password: string, };

/**
 * An entry the admin shares with everyone, as they first give it.
 */
export type NewSharedEntry = { shared: Shared, kind: EntryKind,
/**
 * The variable's name, or the file's path relative to the home, which may start with `~/`.
 */
target: string, secret: boolean, template?: boolean, executable?: boolean, applyToNew: boolean, value: ValueInput, };

/**
 * `"any"`, or the only ports the admin allows.
 */
export type OfferedPorts = "any" | Array<Port>;

/**
 * What a user's laptop needs to log in with opkssh, for the connect page.
 */
export type OpksshLogin = { issuer: string, clientId: string,
/**
 * How long a certificate lasts.
 */
lifetimeHours: number, };

/**
 * What a public hostname's port speaks.
 */
export type Origin = "http" | "https";

export type OwnedSandbox = { owner: Owner, name: SandboxName,
/**
 * A catalog image's key, or the image its owner named, written out in full.
 */
image: string, size: SizeKey, isDefault: boolean, ssh: SandboxSsh, createdAt: string,
/**
 * Runs without the latest change to its setup, which a restart applies.
 */
staleSetup: boolean,
/**
 * When `corral delete` inside it scheduled its deletion for, unless its owner cancels.
 */
deleteAt: string | null,
/**
 * What its first start clones into its home.
 */
repository: Repository | null,
/**
 * Where the home network reaches it, when it asks to be.
 */
reach: Reach | null,
/**
 * What it exposes outside the home network.
 */
exposures: Exposures, } & ({ "state": "starting" } | { "state": "running" } | { "state": "sleeping" } | { "state": "failed", "detail": string } | { "state": "deleting" });

export type Owner = { handle: Handle, picture: PictureUrl | null, };

export type PasswordChange = { current: string, password: string, };

export type PasswordLogin = { username: string, password: string, };

export type PictureUrl = string;

/**
 * A port a sandbox listens on, written `8080/tcp`.
 */
export type Port = { number: number, protocol: Protocol, };

export type Protocol = "tcp" | "udp";

export type Provider = { id: string, label: string, kind: LoginKind,
/**
 * Where the login starts, as `kind` says.
 */
login: string,
/**
 * Where admins manage the provider's accounts, for a provider that keeps them.
 */
accounts: string | null,
/**
 * Where the provider's signed-in users learn how to log in with `opkssh login`, for a
 * provider that vouches for opkssh certificates.
 */
opkssh: string | null, };

/**
 * Whether members may expose ports outside the home network.
 */
export type PublicOffer = { offered: boolean, };

export type PublicSettings = {
/**
 * The config sets a tunnel, which turning exposing on needs.
 */
tunnelAvailable: boolean, enabled: LockedBool, maxPerMember: LockedNumber, templates: LockedTemplates, };

/**
 * The database part of the public settings; `null` leaves the built-in default.
 */
export type PublicSettingsChange = { enabled: boolean | null, maxPerMember: number | null, templates: Array<string> | null, };

/**
 * The ports a sandbox asks to be reached on, and the address and ports the platform has in force.
 */
export type Reach = {
/**
 * What its next start applies; `null` once removed, while the reach in force lasts until then.
 */
requested: Array<Port> | null,
/**
 * The ports the home network reaches it on now.
 */
ports: Array<Port>, address: string | null,
/**
 * Asked for, with no address yet.
 */
pending: boolean,
/**
 * Runs without the latest change to its reach, which a restart applies.
 */
stale: boolean, };

/**
 * Whether members may ask for reach, and on which ports.
 */
export type ReachOffer = { offered: boolean, ports: OfferedPorts, };

/**
 * The ports a sandbox asks to be reached on, at an address of the home network.
 */
export type ReachRequest = { ports: Array<Port>, };

export type ReachSettings = { enabled: LockedBool, maxPerMember: LockedNumber, ports: LockedPorts, };

/**
 * The database part of the reach settings; `null` leaves the built-in default.
 */
export type ReachSettingsChange = { enabled: boolean | null, maxPerMember: number | null, ports: AllowedPorts | null, };

export type RegistriesSettings = { registries: Array<RegistrySetting>,
/**
 * Hosts of saved registries the config also sets.
 */
shadowed: Array<string>, };

/**
 * A registry as the admin saves it. The password stays in the environment variable it names.
 */
export type RegistryChange = {
/**
 * The registry's host, with its port if it has one, such as `registry.example.lan:5000`.
 */
registry: string, username: string | null, passwordEnv: string | null,
/**
 * Whether Corral reads image sizes from it over plain HTTP.
 */
plainHttp: boolean, };

export type RegistrySetting = { source: Source,
/**
 * Whether the password variable is set where Corral runs.
 */
passwordSet: boolean,
/**
 * The registry's host, with its port if it has one, such as `registry.example.lan:5000`.
 */
registry: string, username: string | null, passwordEnv: string | null,
/**
 * Whether Corral reads image sizes from it over plain HTTP.
 */
plainHttp: boolean, };

/**
 * A git repository a sandbox clones at its first start, and the branch to check out, else the
 * repository's default.
 */
export type Repository = { url: string, branch?: string | null, };

export type Role = "member" | "admin";

export type Sandbox = { name: SandboxName,
/**
 * A catalog image's key, or the image its owner named, written out in full.
 */
image: string, size: SizeKey, isDefault: boolean, ssh: SandboxSsh, createdAt: string,
/**
 * Runs without the latest change to its setup, which a restart applies.
 */
staleSetup: boolean,
/**
 * When `corral delete` inside it scheduled its deletion for, unless its owner cancels.
 */
deleteAt: string | null,
/**
 * What its first start clones into its home.
 */
repository: Repository | null,
/**
 * Where the home network reaches it, when it asks to be.
 */
reach: Reach | null,
/**
 * What it exposes outside the home network.
 */
exposures: Exposures, } & ({ "state": "starting" } | { "state": "running" } | { "state": "sleeping" } | { "state": "failed", "detail": string } | { "state": "deleting" });

/**
 * The image and size a user's new sandbox gets when its creation names none.
 */
export type SandboxDefaults = { image: ImageKey, size: SizeKey, };

/**
 * A sandbox with what its engine reports about how it runs, for admins.
 */
export type SandboxDetails = { sandbox: OwnedSandbox, facts: Array<Fact>,
/**
 * The most recent first.
 */
events: Array<EngineEvent>, };

export type SandboxName = string;

export type SandboxSsh = { username: SshUsername, host: string, port: number, };

export type SandboxStatus = { "state": "starting" } | { "state": "running" } | { "state": "sleeping" } | { "state": "failed", "detail": string } | { "state": "deleting" };

export type ScheduledDeletion = { deleteAt: string, };

/**
 * An entry as a member sees it: their own, or one the admin shares, whose secret value shows
 * nothing but its size.
 */
export type SetupEntry = {
/**
 * How the admin shares it, for an entry that is not the member's own.
 */
shared: Shared | null,
/**
 * The sandboxes it reaches, by name: those attached to it, or every one for a required
 * entry.
 */
sandboxes: Array<EntryUse>,
/**
 * Whether an entry made earlier has the same target, as only entries made before targets
 * were unique can.
 */
duplicate: boolean,
/**
 * For the member's own entry: whether it takes the place of an offered one.
 */
shadows: boolean,
/**
 * For an offered entry: whether an entry of the member's takes its place.
 */
shadowed: boolean, id: string, kind: EntryKind,
/**
 * The variable's name, or the file's path relative to the home.
 */
target: string, secret: boolean,
/**
 * For a text file: each `{{ NAME }}` takes the value of the variable `NAME` attached to
 * the same sandbox.
 */
template: boolean,
/**
 * For a file: whether it is written executable.
 */
executable: boolean,
/**
 * Whether each new sandbox is attached to it.
 */
applyToNew: boolean, value: StoredValue, createdAt: string,
/**
 * For a template: the variables its own value refers to.
 */
references: Array<VariableName>, };

/**
 * Who a "people" hostname is shared with besides its owner: email addresses, groups of the
 * identity provider, and members by handle.
 */
export type Share = { emails: Array<string>, groups: Array<string>, members: Array<string>, };

/**
 * How a shared entry reaches members' sandboxes.
 */
export type Shared = "required" | "offered";

/**
 * A shared entry as the admin sees it.
 */
export type SharedEntry = { shared: Shared,
/**
 * How many sandboxes are attached to it, none for a required entry, which reaches every one.
 */
attached: number,
/**
 * The members with an entry of their own in its place, by handle.
 */
shadowedBy: Array<Handle>, id: string, kind: EntryKind,
/**
 * The variable's name, or the file's path relative to the home.
 */
target: string, secret: boolean,
/**
 * For a text file: each `{{ NAME }}` takes the value of the variable `NAME` attached to
 * the same sandbox.
 */
template: boolean,
/**
 * For a file: whether it is written executable.
 */
executable: boolean,
/**
 * Whether each new sandbox is attached to it.
 */
applyToNew: boolean, value: StoredValue, createdAt: string,
/**
 * For a template: the variables its own value refers to.
 */
references: Array<VariableName>, };

/**
 * What a shared entry becomes, how it is shared included.
 */
export type SharedEntryChange = { shared: Shared, kind: EntryKind, target: string, secret: boolean, template: boolean, executable: boolean, applyToNew: boolean, value?: ValueInput, };

export type SizeKey = string;

export type SizeSetting = { source: Source, key: SizeKey, label: string, cpuRequest: string, cpuLimit: string, memoryRequest: string, memoryLimit: string, homeSize: string, enabled: boolean, };

/**
 * Who owns a setting: the config file, the admin through the web UI, or Corral itself for the
 * built-in image or size offered while neither the config nor the database has one.
 */
export type Source = "config" | "database" | "builtin";

/**
 * Where people point their SSH client.
 */
export type SshEndpoint = { host: string, port: number, };

export type SshKey = { id: string, label: string, publicKey: string, fingerprint: string, createdAt: string, };

/**
 * `<handle>`, or `<sandbox>.<handle>`. Neither part holds a dot, and nothing in either needs
 * encoding in an `ssh://` URI.
 */
export type SshUsername = string;

export type StoredValue = { setAt: string,
/**
 * In bytes.
 */
size: number, } & ({ "shown": "text", text: string, } | { "shown": "binary", base64: string, } | { "shown": "masked", length: number, head: string | null, tail: string | null, } | { "shown": "hidden" });

/**
 * A template as one sandbox would get it at its next start, each secret variable masked.
 */
export type TemplatePreview = { text: string,
/**
 * The variables it refers to that are not attached to the sandbox, left as written.
 */
unresolved: Array<VariableName>, };

export type User = { id: string, handle: Handle, email: string | null, picture: PictureUrl | null, role: Role, status: UserStatus, createdAt: string,
/**
 * The identity provider they log in with.
 */
provider: string,
/**
 * Who the provider says they are, in the provider's own terms.
 */
subject: string,
/**
 * How many sandboxes they may have in place of the limit.
 */
allowance: Allowance | null,
/**
 * What names their public hostnames in place of the settings' templates.
 */
hostnameTemplates: Array<string> | null, };

/**
 * Logins, sessions and SSH need `Active`. A `Deleting` user is being deleted, which only that
 * deletion may finish.
 */
export type UserStatus = "active" | "disabled" | "deleting";

/**
 * The most bytes one variable may take as `NAME=value` with a terminating NUL.
 */
export const VARIABLE_LIMIT = 131072;

/**
 * A value as someone sends it: text, or any bytes in standard base64.
 */
export type ValueInput = { "text": string } | { "base64": string };

export type VariableName = string;

export type Wake = { ready: boolean, };
