use std::net::{IpAddr, Ipv4Addr};
use std::num::NonZeroU64;

use ipnet::Ipv4Net;
use serde::Deserialize;
use serde::de::{self, Deserializer};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DockerConfig {
    /// The network sandboxes join, which nothing of Corral's is on: the gate reaches sandboxes
    /// through Docker.
    pub network: String,
    /// The subnet Corral makes the network with when it is missing. Without one, Corral takes a
    /// subnet Docker's default pool has free.
    pub subnet: Option<Ipv4Net>,
    /// The Corral overlay every sandbox mounts at /opt/corral, pulled when Corral starts and
    /// pinned to the image it names then.
    pub overlay_image: String,
    /// The address the Docker host answers on for the home network, where a sandbox's reach
    /// publishes its ports. Left at 0.0.0.0, they are published on every address of the host,
    /// and no address is reported for a sandbox.
    pub host_address: IpAddr,
    pub connector: ConnectorResources,
}

impl Default for DockerConfig {
    fn default() -> Self {
        Self {
            network: "corral-sandboxes".to_owned(),
            subnet: None,
            overlay_image: "ghcr.io/adamaq01/corral-overlay:latest".to_owned(),
            host_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            connector: ConnectorResources::default(),
        }
    }
}

/// What the connector beside a sandbox requests and may use, apart from the sandbox's own size,
/// in Kubernetes quantities such as `50m` and `64Mi`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConnectorResources {
    /// In thousandths of a CPU: its weight when the host is busy, as Kubernetes weighs a request.
    #[serde(deserialize_with = "cpu")]
    pub cpu_request: NonZeroU64,
    /// In bytes: what the host leaves it when memory runs short.
    #[serde(deserialize_with = "memory")]
    pub memory_request: NonZeroU64,
    #[serde(deserialize_with = "memory")]
    pub memory_limit: NonZeroU64,
}

impl Default for ConnectorResources {
    fn default() -> Self {
        Self {
            cpu_request: NonZeroU64::new(50).expect("not zero"),
            memory_request: NonZeroU64::new(64 << 20).expect("not zero"),
            memory_limit: NonZeroU64::new(256 << 20).expect("not zero"),
        }
    }
}

fn cpu<'de, D: Deserializer<'de>>(deserializer: D) -> Result<NonZeroU64, D::Error> {
    let text = String::deserialize(deserializer)?;
    corral_core::domain::cpu_millis(&text).map_err(de::Error::custom)
}

fn memory<'de, D: Deserializer<'de>>(deserializer: D) -> Result<NonZeroU64, D::Error> {
    let text = String::deserialize(deserializer)?;
    corral_core::domain::bytes(&text).map_err(de::Error::custom)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{ConnectorResources, DockerConfig};

    #[test]
    fn the_connector_takes_kubernetes_quantities_and_defaults_to_50m_64mi_and_256mi() {
        let parsed: DockerConfig =
            serde_json::from_value(json!({"connector": {"memory_limit": "512Mi"}})).unwrap();
        assert_eq!(
            (
                parsed.connector.cpu_request.get(),
                parsed.connector.memory_request.get(),
                parsed.connector.memory_limit.get()
            ),
            (50, 64 << 20, 512 << 20)
        );
        assert_eq!(
            DockerConfig::default().connector,
            ConnectorResources::default()
        );
        let refused =
            serde_json::from_value::<DockerConfig>(json!({"connector": {"cpu_request": "lots"}}))
                .unwrap_err()
                .to_string();
        assert!(refused.contains("lots"), "{refused}");
    }
}
