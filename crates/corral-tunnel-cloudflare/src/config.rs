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
    #[serde(default = "base_url")]
    pub base_url: Url,
}

fn base_url() -> Url {
    Url::parse("https://api.cloudflare.com/client/v4").expect("the API's URL parses")
}
