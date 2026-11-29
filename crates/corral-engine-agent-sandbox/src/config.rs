use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::ResourceRequirements;
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSandboxConfig {
    pub namespace: String,
    pub service_account: String,
    /// Without it, home volumes use the cluster's default storage class.
    #[serde(default)]
    pub storage_class: Option<String>,
    /// The Corral overlay every sandbox mounts at /opt/corral, as an image volume.
    #[serde(default = "overlay_image")]
    pub overlay_image: String,
    /// Secrets in the namespace that sandbox pods pull their images and the overlay with.
    #[serde(default)]
    pub image_pull_secrets: Vec<String>,
    #[serde(default)]
    pub reach: ReachConfig,
    /// What the connector beside a sandbox that exposes something requests and may use, apart
    /// from the sandbox's own size.
    #[serde(default = "connector_resources")]
    pub connector_resources: ResourceRequirements,
}

/// The Service of type `LoadBalancer` a sandbox with reach gets, whose address the load balancer
/// assigns.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReachConfig {
    /// The `MetalLB` address pool the address comes from. Without it, any pool `MetalLB` assigns
    /// from on its own.
    pub address_pool: Option<String>,
    pub load_balancer_class: Option<String>,
    pub annotations: BTreeMap<String, String>,
}

fn overlay_image() -> String {
    "ghcr.io/adamaq01/corral-overlay:latest".to_owned()
}

pub(crate) fn connector_resources() -> ResourceRequirements {
    let quantities = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(name, quantity)| ((*name).to_owned(), Quantity((*quantity).to_owned())))
            .collect()
    };
    ResourceRequirements {
        requests: Some(quantities(&[("cpu", "50m"), ("memory", "64Mi")])),
        limits: Some(quantities(&[("memory", "256Mi")])),
        ..ResourceRequirements::default()
    }
}
