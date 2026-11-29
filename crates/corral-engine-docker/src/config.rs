use std::net::{IpAddr, Ipv4Addr};

use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DockerConfig {
    /// The network sandboxes join, which nothing of Corral's is on: the gate reaches sandboxes
    /// through Docker.
    pub network: String,
    /// The Corral overlay every sandbox mounts at /opt/corral, pulled when Corral starts and
    /// pinned to the image it names then.
    pub overlay_image: String,
    /// The address the Docker host answers on for the home network, where a sandbox's reach
    /// publishes its ports. Left at 0.0.0.0, they are published on every address of the host,
    /// and no address is reported for a sandbox.
    pub host_address: IpAddr,
}

impl Default for DockerConfig {
    fn default() -> Self {
        Self {
            network: "corral-sandboxes".to_owned(),
            overlay_image: "ghcr.io/adamaq01/corral-overlay:latest".to_owned(),
            host_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        }
    }
}
