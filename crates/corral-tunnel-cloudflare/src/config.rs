use serde::Deserialize;
use url::Url;

/// The Cloudflare account and zone Corral makes its tunnels, public hostnames and Access
/// applications in.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudflareConfig {
    /// The environment variable holding the API token, which never sits in the config file.
    pub api_token_env: String,
    pub account_id: String,
    /// The zone that holds the public hostnames' DNS records.
    pub zone_id: String,
    /// The zone's domain, such as `corral.example`, which every public hostname is under.
    pub domain: String,
    #[serde(default)]
    pub access: AccessConfig,
    #[serde(default = "base_url")]
    pub base_url: Url,
}

/// How a visitor signs in to the Access applications Corral makes.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AccessConfig {
    /// The ids of the Zero Trust login methods they offer, or every one of the organization's
    /// when empty.
    pub allowed_identity_providers: Vec<String>,
    /// Instant Auth, which takes a visitor straight to the one login method. On by default when
    /// exactly one is listed.
    pub instant_auth: Option<bool>,
}

fn base_url() -> Url {
    Url::parse("https://api.cloudflare.com/client/v4").expect("the API's URL parses")
}
