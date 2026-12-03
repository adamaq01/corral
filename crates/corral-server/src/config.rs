mod catalog;
mod quantity;

pub use catalog::ConfiguredCatalog;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use corral_core::app::{AllowedPorts, Configured, Registry, Source};
use corral_core::domain::{Hostname, HostnameTemplates, Port};
use corral_engine_agent_sandbox::AgentSandboxConfig;
use corral_engine_docker::DockerConfig;
use corral_frontdoor_gate::GateConfig;
use corral_identity_oidc::OidcConfig;
use corral_secrets_vault::VaultConfig;
use corral_tunnel_cloudflare::CloudflareConfig;
use serde::Deserialize;
use serde::de::{self, Deserializer};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub http: Http,
    #[serde(default)]
    pub identity: Identity,
    #[serde(default)]
    pub secrets: Secrets,
    #[serde(default)]
    pub engine: Engine,
    #[serde(default)]
    pub frontdoor: FrontDoor,
    pub ssh: Ssh,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub reach: Reach,
    #[serde(default)]
    pub public: Public,
    pub tunnel: Option<Tunnel>,
    #[serde(default)]
    pub catalog: ConfiguredCatalog,
    #[serde(default)]
    pub registries: Vec<RegistryEntry>,
}

/// A registry Corral pulls sandbox images from or reads their sizes from, with credentials users
/// never see.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryEntry {
    /// The registry's host, with its port if it has one, such as `registry.example.lan:5000`.
    pub registry: String,
    pub username: Option<String>,
    /// The environment variable holding the password or token, which never sits in this file.
    pub password_env: Option<String>,
    /// Whether Corral reads image sizes from it over plain HTTP.
    #[serde(default)]
    pub plain_http: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Http {
    #[serde(default = "public_addr")]
    pub public_addr: SocketAddr,
    #[serde(default = "internal_addr")]
    pub internal_addr: SocketAddr,
    pub base_url: BaseUrl,
    /// Where sandboxes reach the public API, such as an in-cluster Service. Without it, the base
    /// URL.
    pub sandbox_base_url: Option<BaseUrl>,
    #[serde(default)]
    pub trust_forwarded_for: bool,
    /// The directory of the built web UI, which must hold one. Without it, the UI is served from
    /// `/usr/share/corral/web` when that holds one, as in the server image.
    pub ui_dir: Option<PathBuf>,
}

fn public_addr() -> SocketAddr {
    (Ipv4Addr::UNSPECIFIED, 8080).into()
}

fn internal_addr() -> SocketAddr {
    (Ipv4Addr::UNSPECIFIED, 8081).into()
}

/// An `http://` or `https://` URL with no trailing slash.
#[derive(Clone, Deserialize)]
#[serde(try_from = "String")]
pub struct BaseUrl(String);

impl Http {
    pub fn sandbox_base_url(&self) -> &BaseUrl {
        self.sandbox_base_url.as_ref().unwrap_or(&self.base_url)
    }
}

impl BaseUrl {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_https(&self) -> bool {
        self.0.starts_with("https://")
    }
}

impl TryFrom<String> for BaseUrl {
    type Error = String;

    fn try_from(url: String) -> Result<Self, String> {
        let url = url.trim_end_matches('/');
        if url.starts_with("https://") || url.starts_with("http://") {
            Ok(Self(url.to_owned()))
        } else {
            Err(format!(
                "base_url {url:?} must start with https:// or http://"
            ))
        }
    }
}

/// The login methods that are on: a section turns its method on.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub local: Option<Local>,
    pub oidc: Option<OidcConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Local {}

// Variants without fields are written `{}`: a unit variant of a tagged enum accepts unknown keys.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Secrets {
    Database {},
    Vault(VaultConfig),
}

impl Default for Secrets {
    fn default() -> Self {
        Self::Database {}
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Engine {
    Docker(DockerConfig),
    AgentSandbox(AgentSandboxConfig),
}

impl Default for Engine {
    fn default() -> Self {
        Self::Docker(DockerConfig::default())
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum FrontDoor {
    #[serde(rename = "gate")]
    Gate(GateConfig),
}

impl Default for FrontDoor {
    fn default() -> Self {
        Self::Gate(GateConfig::default())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ssh {
    pub public_host: String,
    #[serde(default = "public_port")]
    pub public_port: u16,
    #[serde(default = "wake_deadline_secs")]
    pub wake_deadline_secs: u64,
}

fn public_port() -> u16 {
    48291
}

fn wake_deadline_secs() -> u64 {
    20
}

/// A limit the config leaves out is the admin's to set in the web UI.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub max_sandboxes_per_member: Option<usize>,
    pub max_running: Option<usize>,
}

/// A reach setting the config leaves out is the admin's to set in the web UI.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Reach {
    pub enabled: Option<bool>,
    pub max_per_member: Option<usize>,
    /// `"any"`, or a list such as `["8080/tcp", "53/udp"]`.
    #[serde(deserialize_with = "allowed_ports")]
    pub ports: Option<AllowedPorts>,
}

/// A public setting the config leaves out is the admin's to set in the web UI.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Public {
    pub enabled: Option<bool>,
    pub max_per_member: Option<usize>,
    /// Jinja templates for public hostnames, tried first to last.
    pub templates: Option<HostnameTemplates>,
}

/// The tunnelling service public reach goes through.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Tunnel {
    Cloudflare(CloudflareConfig),
    /// Tunnels that reach nothing, for tests.
    Memory {
        domain: String,
    },
}

impl Tunnel {
    fn domain(&self) -> &str {
        match self {
            Self::Cloudflare(cloudflare) => &cloudflare.domain,
            Self::Memory { domain } => domain,
        }
    }
}

fn allowed_ports<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<AllowedPorts>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Written {
        Word(String),
        List(Vec<String>),
    }
    let allowed = match Written::deserialize(deserializer)? {
        Written::Word(word) if word == "any" => AllowedPorts::Any,
        Written::Word(word) => {
            return Err(de::Error::custom(format!(
                "ports is \"any\" or a list such as [\"8080/tcp\"], not {word:?}"
            )));
        }
        Written::List(ports) => AllowedPorts::Only(
            ports
                .iter()
                .map(|port| Port::parse(port))
                .collect::<corral_core::Result<_>>()
                .map_err(de::Error::custom)?,
        ),
    };
    allowed.check().map_err(de::Error::custom)?;
    Ok(Some(allowed))
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid config {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        let limits = &config.limits;
        ensure!(
            limits.max_sandboxes_per_member != Some(0) && limits.max_running != Some(0),
            "[limits] must be at least 1"
        );
        ensure!(
            config.reach.max_per_member != Some(0),
            "[reach] max_per_member must be at least 1"
        );
        ensure!(
            config.public.max_per_member != Some(0),
            "[public] max_per_member must be at least 1"
        );
        ensure!(
            config.public.enabled != Some(true) || config.tunnel.is_some(),
            "[public] needs a [tunnel]"
        );
        if let Some(tunnel) = &config.tunnel {
            Hostname::parse(tunnel.domain()).context("[tunnel] domain")?;
        }
        if let Some(Tunnel::Cloudflare(cloudflare)) = &config.tunnel {
            let access = &cloudflare.access;
            ensure!(
                access.instant_auth != Some(true) || access.allowed_identity_providers.len() == 1,
                "[tunnel] access.instant_auth needs exactly one of \
                 access.allowed_identity_providers"
            );
        }
        ensure!(
            config.identity.local.is_some() || config.identity.oidc.is_some(),
            "no login method: add [identity.local], [identity.oidc] or both"
        );
        for (index, registry) in config.registries.iter().enumerate() {
            ensure!(
                registry.username.is_some() == registry.password_env.is_some(),
                "registry {:?} needs both username and password_env, or neither",
                registry.registry
            );
            ensure!(
                !config.registries[..index]
                    .iter()
                    .any(|other| other.registry.eq_ignore_ascii_case(&registry.registry)),
                "registry {:?} is listed twice",
                registry.registry
            );
        }
        Ok(config)
    }

    /// What the config sets of the catalog, limits, reach, public reach and registries, which
    /// settings show locked.
    #[must_use]
    pub fn configured(&self) -> Configured {
        let catalog = &self.catalog;
        Configured {
            images: catalog.images.clone(),
            sizes: catalog.sizes.clone(),
            defaults: catalog.defaults.clone(),
            named_images: catalog.named_images.clone(),
            max_sandboxes_per_member: self.limits.max_sandboxes_per_member,
            max_running: self.limits.max_running,
            registries: self
                .registries
                .iter()
                .map(|entry| Registry {
                    registry: entry.registry.clone(),
                    username: entry.username.clone(),
                    password_env: entry.password_env.clone(),
                    plain_http: entry.plain_http,
                    source: Source::Config,
                })
                .collect(),
            reach_enabled: self.reach.enabled,
            reach_max_per_member: self.reach.max_per_member,
            reach_ports: self.reach.ports.clone(),
            public_enabled: self.public.enabled,
            public_max_per_member: self.public.max_per_member,
            public_templates: self.public.templates.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use corral_core::app::{AllowedPorts, Registry, Source};
    use corral_core::domain::{HostnameTemplates, Port};
    use corral_engine_agent_sandbox::ReachConfig;
    use corral_identity_oidc::ExpiryPolicy;
    use corral_secrets_vault::VaultAuth;

    use super::{Config, Engine, FrontDoor, Secrets, Tunnel};

    const EXAMPLE: &str = include_str!("../config.example.toml");
    const COMPOSE: &str = include_str!("../../../deploy/compose/config.toml");
    const MINIMAL: &str = r#"
        [http]
        base_url = "http://corral.lan:8080"
        [identity.local]
        [ssh]
        public_host = "corral.lan"
    "#;
    const MEMORY_TUNNEL: &str = "[tunnel]\nkind = \"memory\"\ndomain = \"corral.example\"";
    const CLOUDFLARE_TUNNEL: &str = "[tunnel]\nkind = \"cloudflare\"\n\
                                     api_token_env = \"CORRAL_CLOUDFLARE_API_TOKEN\"\n\
                                     account_id = \"acc-1\"\nzone_id = \"zone-1\"\n\
                                     domain = \"corral.example\"";

    fn rejection(text: &str) -> String {
        match Config::parse(text) {
            Ok(_) => panic!("accepted:\n{text}"),
            Err(error) => format!("{error:#}"),
        }
    }

    #[test]
    fn compose_config_parses() {
        let sections: Vec<String> = toml::from_str::<toml::Table>(COMPOSE)
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(sections, ["http", "identity", "ssh"]);

        let config = Config::parse(COMPOSE).unwrap();
        assert_eq!(config.http.public_addr.to_string(), "0.0.0.0:8080");
        assert_eq!(config.http.internal_addr.to_string(), "0.0.0.0:8081");
        assert!(!config.http.trust_forwarded_for);
        assert!(config.http.ui_dir.is_none());
        assert!(config.identity.local.is_some());
        assert!(config.identity.oidc.is_none());
        assert!(matches!(config.secrets, Secrets::Database {}));
        assert!(matches!(
            &config.engine,
            Engine::Docker(docker) if docker.network == "corral-sandboxes"
        ));
        assert!(config.limits.max_running.is_none());
        assert_eq!(config.ssh.public_port, 48291);
        assert!(config.limits.max_sandboxes_per_member.is_none());
        assert_eq!(config.ssh.wake_deadline_secs, 20);
        let configured = config.configured();
        assert!(configured.images.is_empty() && configured.sizes.is_empty());
    }

    #[test]
    fn example_config_parses() {
        let config = Config::parse(EXAMPLE).unwrap();
        let configured = config.configured();
        assert!(config.http.base_url.is_https());
        assert!(config.http.trust_forwarded_for);
        let oidc = config.identity.oidc.unwrap();
        assert_eq!(oidc.scopes, ["openid", "profile", "email", "groups"]);
        assert_eq!(
            (oidc.member_group.as_str(), oidc.admin_group.as_str()),
            ("corral-users", "corral-admins")
        );
        let opkssh = oidc.opkssh.unwrap();
        assert_eq!(
            (opkssh.client_id.as_str(), opkssh.policy),
            ("opkssh", ExpiryPolicy::Hours24)
        );
        assert!(config.identity.local.is_none());
        let FrontDoor::Gate(gate) = &config.frontdoor;
        assert_eq!(gate.lockout_exempt_networks.len(), 1);
        assert_eq!(gate.server_url, "http://corral.corral.svc:8081");
        let Engine::AgentSandbox(agent) = config.engine else {
            panic!("the example runs on agent-sandbox");
        };
        assert_eq!(agent.namespace, "corral-sandboxes");
        assert_eq!(agent.storage_class.as_deref(), Some("tns-csi-nvmeof"));
        assert_eq!(agent.reach.address_pool.as_deref(), Some("default"));
        assert!(matches!(config.secrets, Secrets::Database {}));
        let sizes: Vec<_> = configured
            .sizes
            .iter()
            .map(|size| (size.key.as_str(), size.source))
            .collect();
        assert_eq!(
            sizes,
            [("small", Source::Config), ("large", Source::Config)]
        );
        assert_eq!(
            (configured.max_sandboxes_per_member, configured.max_running),
            (Some(5), Some(6))
        );
        let small = configured.sizes[0].resources;
        assert_eq!(
            (small.cpu_millis.request(), small.cpu_millis.limit()),
            (500, 2000)
        );
        assert_eq!(
            (small.memory_bytes.request(), small.memory_bytes.limit()),
            (1 << 30, 4 << 30)
        );
        assert_eq!(small.home_bytes.get(), 10 << 30);
    }

    #[test]
    fn engine_kinds_select_their_fields() {
        let message = rejection(&format!("{MINIMAL}\n[engine]\nkind = \"podman\""));
        assert!(message.contains("unknown variant `podman`"), "{message}");
        let message = rejection(&format!("{MINIMAL}\n[engine]\nnetwork = \"x\""));
        assert!(message.contains("missing field `kind`"), "{message}");
        let message = rejection(&format!("{MINIMAL}\n[engine]\nkind = \"agent-sandbox\""));
        assert!(message.contains("missing field `namespace`"), "{message}");
        let message = rejection(&format!(
            "{MINIMAL}\n[engine]\nkind = \"docker\"\nnamespace = \"x\""
        ));
        assert!(message.contains("unknown field `namespace`"), "{message}");

        let config = Config::parse(&format!(
            "{MINIMAL}\n[engine]\nkind = \"agent-sandbox\"\nnamespace = \"n\"\n\
             service_account = \"s\""
        ))
        .unwrap();
        assert!(
            matches!(config.engine, Engine::AgentSandbox(agent) if agent.storage_class.is_none())
        );

        let config = Config::parse(&format!(
            "{MINIMAL}\n[engine]\nkind = \"docker\"\nnetwork = \"lan\""
        ))
        .unwrap();
        assert!(matches!(config.engine, Engine::Docker(docker) if docker.network == "lan"));
    }

    #[test]
    fn the_docker_engine_takes_the_subnet_of_the_network_it_makes() {
        let docker = |engine: &str| {
            Config::parse(&format!("{MINIMAL}\n[engine]\nkind = \"docker\"\n{engine}")).map(
                |config| match config.engine {
                    Engine::Docker(docker) => docker.subnet,
                    Engine::AgentSandbox(_) => panic!("a Docker engine was configured"),
                },
            )
        };
        assert_eq!(docker("").unwrap(), None);
        assert_eq!(
            docker(r#"subnet = "10.77.0.0/24""#).unwrap(),
            Some("10.77.0.0/24".parse().unwrap())
        );
        for refused in [r#"subnet = "10.77.0.0""#, r#"subnet = "fd00::/64""#] {
            assert!(docker(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn agent_sandbox_reach_names_its_pool_and_otherwise_leaves_it_to_the_load_balancer() {
        let agent = |reach: &str| {
            let text = format!(
                "{MINIMAL}\n[engine]\nkind = \"agent-sandbox\"\nnamespace = \"n\"\n\
                 service_account = \"s\"\n{reach}"
            );
            match Config::parse(&text).unwrap().engine {
                Engine::AgentSandbox(agent) => agent.reach,
                Engine::Docker(_) => panic!("{text}"),
            }
        };
        assert_eq!(agent(""), ReachConfig::default());
        assert_eq!(
            agent(
                "[engine.reach]\naddress_pool = \"default\"\n\
                 load_balancer_class = \"metallb.io/metallb\"\n\
                 annotations = { \"lan.example/team\" = \"home\" }"
            ),
            ReachConfig {
                address_pool: Some("default".to_owned()),
                load_balancer_class: Some("metallb.io/metallb".to_owned()),
                annotations: BTreeMap::from([("lan.example/team".to_owned(), "home".to_owned())]),
            }
        );
        let message = rejection(&format!(
            "{MINIMAL}\n[engine]\nkind = \"agent-sandbox\"\nnamespace = \"n\"\n\
             service_account = \"s\"\n[engine.reach]\npool = \"default\""
        ));
        assert!(message.contains("unknown field `pool`"), "{message}");
    }

    #[test]
    fn the_docker_host_address_is_read_and_defaults_to_every_address() {
        let docker = |text: &str| match Config::parse(text).unwrap().engine {
            Engine::Docker(docker) => docker.host_address.to_string(),
            Engine::AgentSandbox(_) => panic!("{text}"),
        };
        assert_eq!(docker(MINIMAL), "0.0.0.0");
        assert_eq!(
            docker(&format!(
                "{MINIMAL}\n[engine]\nkind = \"docker\"\nhost_address = \"192.168.1.10\""
            )),
            "192.168.1.10"
        );
        let message = rejection(&format!(
            "{MINIMAL}\n[engine]\nkind = \"docker\"\nhost_address = \"corral.lan\""
        ));
        assert!(message.contains("invalid IP address syntax"), "{message}");
    }

    #[test]
    fn secret_stores_select_their_fields() {
        let secrets = |auth: &str| {
            format!(
                "{MINIMAL}\n[secrets]\nkind = \"vault\"\naddress = \"http://vault:8200\"\n\
                 [secrets.auth]\n{auth}"
            )
        };
        let message = rejection(&secrets("kind = \"kubernetes\""));
        assert!(message.contains("missing field `role`"), "{message}");
        let message = rejection(&secrets("kind = \"token\"\nrole = \"corral\""));
        assert!(message.contains("unknown field `role`"), "{message}");
        let message = rejection(&secrets("kind = \"token\"\ntoken = \"s.in-the-file\""));
        assert!(message.contains("unknown field `token`"), "{message}");
        let message = rejection(&format!("{MINIMAL}\n[secrets]\nkind = \"vault\""));
        assert!(message.contains("missing field `address`"), "{message}");
        let message = rejection(&format!(
            "{MINIMAL}\n[secrets]\nkind = \"database\"\naddress = \"x\""
        ));
        assert!(message.contains("unknown field `address`"), "{message}");

        let config = Config::parse(&secrets("kind = \"kubernetes\"\nrole = \"corral\"")).unwrap();
        let Secrets::Vault(vault) = config.secrets else {
            panic!("vault was configured");
        };
        assert_eq!(
            (vault.mount.as_str(), vault.path_prefix.as_str()),
            ("secret", "corral")
        );
        assert!(matches!(
            vault.auth,
            VaultAuth::Kubernetes { role, jwt_path }
                if role == "corral"
                    && jwt_path.ends_with("kubernetes.io/serviceaccount/token")
        ));

        let config = Config::parse(&secrets("kind = \"token\"")).unwrap();
        assert!(matches!(
            config.secrets,
            Secrets::Vault(vault) if matches!(vault.auth, VaultAuth::Token { .. })
        ));
    }

    #[test]
    fn no_login_method_is_rejected() {
        let message = rejection(
            "[http]\nbase_url = \"http://corral.lan\"\n[ssh]\npublic_host = \"corral.lan\"",
        );
        assert!(message.contains("no login method"), "{message}");
        let message =
            rejection(&MINIMAL.replace("[identity.local]", "[identity.local]\nenabled = false"));
        assert!(message.contains("unknown field `enabled`"), "{message}");
    }

    #[test]
    fn catalog_sizes_are_parsed_and_validated() {
        let size = |cpu_request: &str, memory_limit: &str| {
            format!(
                "[[catalog.sizes]]\nkey = \"small\"\nlabel = \"Small\"\n\
                 cpu_request = \"{cpu_request}\"\ncpu_limit = \"1\"\nmemory_request = \"1Gi\"\n\
                 memory_limit = \"{memory_limit}\"\nhome_size = \"1Gi\""
            )
        };
        let message = rejection(&format!(
            "{MINIMAL}\n{}\n{}",
            size("1", "1Gi"),
            size("1", "1Gi")
        ));
        assert!(message.contains("listed twice"), "{message}");
        let message = rejection(&format!("{MINIMAL}\n{}", size("2", "1Gi")));
        assert!(
            message.contains("\"small\"") && message.contains("above its limit"),
            "{message}"
        );
        let message = rejection(&format!("{MINIMAL}\n{}", size("1", "lots")));
        assert!(message.contains("\"lots\""), "{message}");
        let message = rejection(&format!(
            "{MINIMAL}\n[[catalog.images]]\nkey = \"a\"\nlabel = \"A\"\nreference = \"a\"\n\
             [[catalog.images]]\nkey = \"a\"\nlabel = \"A\"\nreference = \"a\""
        ));
        assert!(message.contains("image \"a\" is listed twice"), "{message}");

        let empty = Config::parse(&format!("{MINIMAL}\n[catalog]"))
            .unwrap()
            .configured();
        assert!(empty.images.is_empty() && empty.sizes.is_empty() && empty.defaults.is_none());

        let configured = Config::parse(&format!(
            "{MINIMAL}\n[[catalog.images]]\nkey = \"debian\"\nlabel = \"Debian\"\n\
             reference = \"example.org/debian\""
        ))
        .unwrap()
        .configured();
        let images: Vec<_> = configured
            .images
            .iter()
            .map(|image| (image.key.as_str(), image.source))
            .collect();
        assert_eq!(images, [("debian", Source::Config)]);
        assert!(configured.sizes.is_empty() && configured.defaults.is_none());
    }

    #[test]
    fn the_old_limit_name_is_refused_naming_the_new_one() {
        let message = rejection(&format!("{MINIMAL}\n[limits]\nmax_sandboxes_per_user = 3"));
        assert!(
            message.contains("max_sandboxes_per_user")
                && message.contains("max_sandboxes_per_member"),
            "{message}"
        );
        let limits = Config::parse(&format!("{MINIMAL}\n[limits]\nmax_running = 3"))
            .unwrap()
            .configured();
        assert_eq!(
            (limits.max_sandboxes_per_member, limits.max_running),
            (None, Some(3))
        );
    }

    #[test]
    fn a_limit_of_zero_is_refused() {
        for limit in ["max_sandboxes_per_member", "max_running"] {
            let message = rejection(&format!("{MINIMAL}\n[limits]\n{limit} = 0"));
            assert!(
                message.contains("[limits] must be at least 1"),
                "{limit}: {message}"
            );
        }
        let limits = Config::parse(&format!(
            "{MINIMAL}\n[limits]\nmax_sandboxes_per_member = 1\nmax_running = 1"
        ))
        .unwrap()
        .configured();
        assert_eq!(
            (limits.max_sandboxes_per_member, limits.max_running),
            (Some(1), Some(1))
        );
    }

    #[test]
    fn a_configured_catalog_takes_descriptions_enabled_flags_and_explicit_defaults() {
        let images = "[[catalog.images]]\nkey = \"first\"\nlabel = \"First\"\n\
                      reference = \"example.org/first\"\n\
                      description = \"Kept for old sandboxes\"\nenabled = false\n\
                      [[catalog.images]]\nkey = \"second\"\nlabel = \"Second\"\n\
                      reference = \"example.org/second\"";
        let picking = |defaults: &str| format!("{MINIMAL}\n[catalog]\n{defaults}\n{images}");
        let configured = Config::parse(&picking(
            "default_image = \"second\"\ndefault_size = \"small\"",
        ))
        .unwrap()
        .configured();
        let first = &configured.images[0];
        assert_eq!(
            (first.description.as_str(), first.enabled, first.source),
            ("Kept for old sandboxes", false, Source::Config)
        );
        assert!(configured.images[1].enabled);
        let defaults = configured.defaults.unwrap();
        assert_eq!(
            (defaults.image.as_str(), defaults.size.as_str()),
            ("second", "small")
        );

        for (defaults, expected) in [
            (
                "default_image = \"second\"",
                "default_image and default_size go together",
            ),
            (
                "default_size = \"small\"",
                "default_image and default_size go together",
            ),
            (
                "default_image = \"first\"\ndefault_size = \"small\"",
                "the default image \"first\" is not an enabled image",
            ),
        ] {
            let message = rejection(&picking(defaults));
            assert!(message.contains(expected), "{defaults}: {message}");
        }
    }

    #[test]
    fn named_images_and_registries_are_parsed_and_validated() {
        let config = Config::parse(&format!(
            "{MINIMAL}\n[catalog.named_images]\nregistries = [\"ghcr.io/acme\", \"docker.io\"]\n\
             max_size = \"2Gi\"\n[[registries]]\nregistry = \"ghcr.io\"\nusername = \"corral\"\n\
             password_env = \"CORRAL_GHCR_TOKEN\""
        ))
        .unwrap();
        let configured = config.configured();
        let named = configured.named_images.unwrap();
        assert_eq!(named.registries, ["ghcr.io/acme", "docker.io"]);
        assert_eq!(named.max_bytes.get(), 2 << 30);
        assert!(configured.images.is_empty() && configured.sizes.is_empty());
        assert_eq!(
            configured.registries,
            [Registry {
                registry: "ghcr.io".to_owned(),
                username: Some("corral".to_owned()),
                password_env: Some("CORRAL_GHCR_TOKEN".to_owned()),
                plain_http: false,
                source: Source::Config,
            }]
        );
        let plain = Config::parse(MINIMAL).unwrap().configured();
        assert!(plain.named_images.is_none() && plain.registries.is_empty());

        for (extra, expected) in [
            (
                "[catalog.named_images]\nregistries = []\nmax_size = \"1Gi\"",
                "lists no registry",
            ),
            (
                "[catalog.named_images]\nregistries = [\"ghcr.io\"]\nmax_size = \"lots\"",
                "\"lots\"",
            ),
            (
                "[catalog.named_images]\nregistries = [\"ghcr.io\"]",
                "missing field `max_size`",
            ),
            (
                "[[registries]]\nregistry = \"ghcr.io\"\nusername = \"corral\"",
                "needs both username and password_env",
            ),
            (
                "[[registries]]\nregistry = \"ghcr.io\"\n[[registries]]\nregistry = \"GHCR.io\"",
                "listed twice",
            ),
            (
                "[[registries]]\nregistry = \"ghcr.io\"\npassword = \"in-the-file\"",
                "unknown field `password`",
            ),
        ] {
            let message = rejection(&format!("{MINIMAL}\n{extra}"));
            assert!(message.contains(expected), "{extra}: {message}");
        }
    }

    #[test]
    fn the_front_door_takes_lockout_exempt_networks_in_cidr_notation() {
        let frontdoor = |networks: &str| {
            format!(
                "{MINIMAL}\n[frontdoor]\nkind = \"gate\"\n\
                 lockout_exempt_networks = {networks}"
            )
        };
        let FrontDoor::Gate(gate) = Config::parse(MINIMAL).unwrap().frontdoor;
        assert!(gate.lockout_exempt_networks.is_empty());
        assert_eq!(gate.listen_addr.to_string(), "0.0.0.0:2222");
        assert_eq!(gate.server_url, "http://corral:8081");
        let config = Config::parse(&frontdoor(r#"["10.42.0.0/16", "fd00:42::/48"]"#)).unwrap();
        let FrontDoor::Gate(gate) = config.frontdoor;
        assert_eq!(gate.lockout_exempt_networks.len(), 2);

        for (networks, expected) in [
            (
                r#"["10.42.0.0"]"#,
                r#""10.42.0.0" is not a network in CIDR notation"#,
            ),
            (r#"["10.42.0.0/33"]"#, r#""10.42.0.0/33" is not a network"#),
            (r#"["10.42.0.0/16", "pods"]"#, r#""pods" is not a network"#),
            (r#""10.42.0.0/16""#, "expected a sequence"),
        ] {
            let message = rejection(&frontdoor(networks));
            assert!(message.contains(expected), "{networks}: {message}");
        }
        let message = rejection(&format!(
            "{MINIMAL}\n[frontdoor]\nkind = \"gate\"\nlockout_exempt_network = []"
        ));
        assert!(
            message.contains("unknown field `lockout_exempt_network`"),
            "{message}"
        );
    }

    #[test]
    fn reach_is_read_into_configured() {
        let reach = |text: &str| {
            let configured = Config::parse(text).unwrap().configured();
            (
                configured.reach_enabled,
                configured.reach_max_per_member,
                configured.reach_ports,
            )
        };
        let port = |text| Port::parse(text).unwrap();
        assert_eq!(reach(MINIMAL), (None, None, None));
        assert_eq!(
            reach(&format!(
                "{MINIMAL}\n[reach]\nenabled = true\nmax_per_member = 2\n\
                 ports = [\"8080/tcp\", \"53/udp\"]"
            )),
            (
                Some(true),
                Some(2),
                Some(AllowedPorts::Only(vec![port("8080/tcp"), port("53/udp")]))
            )
        );
        assert_eq!(
            reach(&format!("{MINIMAL}\n[reach]\nports = \"any\"")),
            (None, None, Some(AllowedPorts::Any))
        );
        assert_eq!(
            reach(&format!("{MINIMAL}\n[reach]\nenabled = false")),
            (Some(false), None, None)
        );
    }

    #[test]
    fn a_bad_port_in_reach_is_refused() {
        for (reach, expected) in [
            (r#"ports = ["22/tcp"]"#, "port 22 is the sandbox's SSH port"),
            (
                r#"ports = ["8080/tcp", "http"]"#,
                r#"port "http" must be a number and tcp or udp, such as 8080/tcp"#,
            ),
            (
                r#"ports = ["70000/udp"]"#,
                "port 70000/udp must be from 1 to 65535",
            ),
            (
                r#"ports = ["8080/tcp", "8080/tcp"]"#,
                "port 8080/tcp is listed twice",
            ),
            ("ports = []", "reach.ports lists no port"),
            (
                r#"ports = "all""#,
                r#"ports is "any" or a list such as ["8080/tcp"], not "all""#,
            ),
            (
                "max_per_member = 0",
                "[reach] max_per_member must be at least 1",
            ),
            (r#"address = "10.0.0.5""#, "unknown field `address`"),
        ] {
            let message = rejection(&format!("{MINIMAL}\n[reach]\n{reach}"));
            assert!(message.contains(expected), "{reach}: {message}");
        }
    }

    #[test]
    fn public_is_read_into_configured() {
        let public = |text: &str| {
            let configured = Config::parse(text).unwrap().configured();
            (
                configured.public_enabled,
                configured.public_max_per_member,
                configured.public_templates,
            )
        };
        assert_eq!(public(MINIMAL), (None, None, None));
        let own = HostnameTemplates::new(vec![
            "{{ sandbox }}-{{ user }}.{{ domain }}".to_owned(),
            "{{ hash(8, user, sandbox, port) }}.{{ domain }}".to_owned(),
        ])
        .unwrap();
        assert_eq!(
            public(&format!(
                "{MINIMAL}\n[public]\nenabled = true\nmax_per_member = 2\n\
                 templates = [\"{{{{ sandbox }}}}-{{{{ user }}}}.{{{{ domain }}}}\", \
                 \"{{{{ hash(8, user, sandbox, port) }}}}.{{{{ domain }}}}\"]\n{MEMORY_TUNNEL}"
            )),
            (Some(true), Some(2), Some(own))
        );
        assert_eq!(
            public(&format!("{MINIMAL}\n[public]\nenabled = false")),
            (Some(false), None, None)
        );
    }

    #[test]
    fn a_bad_template_in_public_is_refused() {
        for (public, expected) in [
            (
                r#"templates = ["{{ user }}.{{ domain }}", "{{ prot }}.{{ domain }}"]"#,
                r#"template 2: unknown name "prot""#,
            ),
            (
                "templates = []",
                "a hostname template list needs at least one template",
            ),
            (
                r#"templates = ["{{ random(2) }}.{{ domain }}"]"#,
                "template 1: invalid operation: random(n) takes n from 4 to 32",
            ),
            (
                r#"private_pool = "100.64.0.0/16""#,
                "unknown field `private_pool`",
            ),
            (
                "max_per_member = 0",
                "[public] max_per_member must be at least 1",
            ),
            (r#"domain = "corral.example""#, "unknown field `domain`"),
        ] {
            let message = rejection(&format!("{MINIMAL}\n[public]\n{public}"));
            assert!(message.contains(expected), "{public}: {message}");
        }
    }

    #[test]
    fn a_tunnel_section_selects_its_kind() {
        assert!(Config::parse(MINIMAL).unwrap().tunnel.is_none());
        let config = Config::parse(&format!("{MINIMAL}\n{CLOUDFLARE_TUNNEL}")).unwrap();
        let Some(Tunnel::Cloudflare(cloudflare)) = config.tunnel else {
            panic!("cloudflare was configured");
        };
        assert_eq!(
            (
                cloudflare.api_token_env.as_str(),
                cloudflare.account_id.as_str(),
                cloudflare.zone_id.as_str(),
                cloudflare.domain.as_str(),
                cloudflare.base_url.as_str(),
            ),
            (
                "CORRAL_CLOUDFLARE_API_TOKEN",
                "acc-1",
                "zone-1",
                "corral.example",
                "https://api.cloudflare.com/client/v4",
            )
        );
        assert_eq!(
            (
                cloudflare.access.allowed_identity_providers,
                cloudflare.access.instant_auth
            ),
            (Vec::<String>::new(), None)
        );
        let config = Config::parse(&format!("{MINIMAL}\n{MEMORY_TUNNEL}")).unwrap();
        assert!(matches!(
            config.tunnel,
            Some(Tunnel::Memory { domain }) if domain == "corral.example"
        ));

        for (tunnel, expected) in [
            (
                "[tunnel]\nkind = \"ngrok\"".to_owned(),
                "unknown variant `ngrok`",
            ),
            (
                CLOUDFLARE_TUNNEL.replace("zone_id = \"zone-1\"\n", ""),
                "missing field `zone_id`",
            ),
            (
                format!("{CLOUDFLARE_TUNNEL}\napi_token = \"in-the-file\""),
                "unknown field `api_token`",
            ),
            (
                MEMORY_TUNNEL.replace("corral.example", "Corral.Example"),
                "[tunnel] domain: invalid: hostname \"Corral.Example\"",
            ),
            (
                CLOUDFLARE_TUNNEL.replace("corral.example", "corral"),
                "[tunnel] domain: invalid: hostname \"corral\"",
            ),
        ] {
            let message = rejection(&format!("{MINIMAL}\n{tunnel}"));
            assert!(message.contains(expected), "{tunnel}: {message}");
        }
    }

    #[test]
    fn the_tunnel_names_the_login_methods_of_its_access_applications() {
        let access = |lines: &str| {
            let text = format!("{MINIMAL}\n{CLOUDFLARE_TUNNEL}\n{lines}");
            match Config::parse(&text).map(|config| config.tunnel) {
                Ok(Some(Tunnel::Cloudflare(cloudflare))) => Ok(cloudflare.access),
                Ok(_) => panic!("cloudflare was configured"),
                Err(error) => Err(format!("{error:#}")),
            }
        };
        let one = access("access.allowed_identity_providers = [\"voidauth-id\"]").unwrap();
        assert_eq!(
            (one.allowed_identity_providers, one.instant_auth),
            (vec!["voidauth-id".to_owned()], None)
        );
        let off = access(
            "[tunnel.access]\nallowed_identity_providers = [\"voidauth-id\"]\ninstant_auth = false",
        )
        .unwrap();
        assert_eq!(off.instant_auth, Some(false));
        let on = access(
            "access.allowed_identity_providers = [\"voidauth-id\"]\naccess.instant_auth = true",
        )
        .unwrap();
        assert_eq!(on.instant_auth, Some(true));

        for (lines, expected) in [
            (
                "access.instant_auth = true",
                "[tunnel] access.instant_auth needs exactly one of \
                 access.allowed_identity_providers",
            ),
            (
                "access.allowed_identity_providers = [\"voidauth-id\", \"github-id\"]\n\
                 access.instant_auth = true",
                "[tunnel] access.instant_auth needs exactly one of \
                 access.allowed_identity_providers",
            ),
            (
                "access.allowed_idps = [\"voidauth-id\"]",
                "unknown field `allowed_idps`",
            ),
        ] {
            let message = access(lines).unwrap_err();
            assert!(message.contains(expected), "{lines}: {message}");
        }
    }

    #[test]
    fn public_reach_needs_a_tunnel() {
        let message = rejection(&format!("{MINIMAL}\n[public]\nenabled = true"));
        assert!(message.contains("[public] needs a [tunnel]"), "{message}");
        assert!(Config::parse(&format!("{MINIMAL}\n[public]\nenabled = false")).is_ok());
        let config = Config::parse(&format!(
            "{MINIMAL}\n[public]\nenabled = true\n{MEMORY_TUNNEL}"
        ))
        .unwrap();
        assert_eq!(config.configured().public_enabled, Some(true));
    }

    #[test]
    fn an_idle_section_is_refused() {
        let message = rejection(&format!("{MINIMAL}\n[idle]\ntimeout_secs = 1800"));
        assert!(message.contains("unknown field `idle`"), "{message}");
    }

    #[test]
    fn misspelled_fields_are_rejected() {
        let message = rejection(&format!("{MINIMAL}\n[limits]\nmax_runing = 3"));
        assert!(message.contains("max_runing"), "{message}");
        let message = rejection(&format!("{MINIMAL}\n[access]\nmember_group = \"x\""));
        assert!(message.contains("access"), "{message}");
    }

    #[test]
    fn base_url_needs_an_http_scheme_and_loses_its_trailing_slash() {
        let message = rejection(&MINIMAL.replace("http://corral.lan:8080", "corral.lan"));
        assert!(message.contains("base_url"), "{message}");
        let config =
            Config::parse(&MINIMAL.replace("corral.lan:8080\"", "corral.lan:8080/\"")).unwrap();
        assert_eq!(config.http.base_url.as_str(), "http://corral.lan:8080");
    }

    #[test]
    fn sandboxes_reach_the_base_url_unless_told_otherwise() {
        let config = Config::parse(MINIMAL).unwrap();
        assert_eq!(
            config.http.sandbox_base_url().as_str(),
            "http://corral.lan:8080"
        );
        let config = Config::parse(&MINIMAL.replace(
            "base_url = \"http://corral.lan:8080\"",
            "base_url = \"http://corral.lan:8080\"\nsandbox_base_url = \"http://corral.corral:8080/\"",
        ))
        .unwrap();
        assert_eq!(
            config.http.sandbox_base_url().as_str(),
            "http://corral.corral:8080"
        );
        let message = rejection(&MINIMAL.replace(
            "base_url = \"http://corral.lan:8080\"",
            "base_url = \"http://corral.lan:8080\"\nsandbox_base_url = \"corral:8080\"",
        ));
        assert!(message.contains("base_url"), "{message}");
    }

    #[test]
    fn the_ui_directory_is_optional() {
        assert!(Config::parse(MINIMAL).unwrap().http.ui_dir.is_none());
        let config = Config::parse(&MINIMAL.replace(
            "base_url = \"http://corral.lan:8080\"",
            "base_url = \"http://corral.lan:8080\"\nui_dir = \"/srv/corral-web\"",
        ))
        .unwrap();
        assert_eq!(
            config.http.ui_dir.as_deref(),
            Some(std::path::Path::new("/srv/corral-web"))
        );
    }
}
