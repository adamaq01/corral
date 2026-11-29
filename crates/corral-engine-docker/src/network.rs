use std::collections::HashMap;

use bollard::Docker;
use bollard::models::{Ipam, IpamConfig, NetworkCreateRequest, NetworkInspect};
use corral_core::ports::labels::{MANAGED_BY, MANAGER};
use corral_core::{Error, Result};
use ipnet::Ipv4Net;
use tracing::{info, warn};

use crate::docker_error::is_not_found;
use crate::pinning;

/// Says Corral made the network with a subnet of its own, which pinning a container's address
/// needs: Docker 28 refuses a pinned address on a network whose subnet Docker picked.
const PINNED_SUBNET: &str = "corral.adamaq01.fr/pinned-subnet";
/// How many subnets Corral finds before it gives up making the network.
const TRIES: usize = 3;

/// Makes the network `name` when it is missing, with `subnet`, or without one with the subnet
/// Docker's default pool gives a network made and removed first, so that it overlaps none of the
/// host's networks. Says whether the network pins its containers' addresses, which only one
/// Corral made this way does.
pub(crate) async fn ensure(docker: &Docker, name: &str, subnet: Option<Ipv4Net>) -> Result<bool> {
    match docker.inspect_network(name, None).await {
        Ok(network) if pins(&network) => Ok(true),
        Ok(_) => {
            warn!("{}", made_before_pinning(name));
            Ok(false)
        }
        Err(err) if is_not_found(&err) => make(docker, name, subnet).await.map(|()| true),
        Err(err) => Err(Error::internal("reach the Docker daemon", err)),
    }
}

/// Why a network that does not pin gives no private address.
pub(crate) fn made_before_pinning(name: &str) -> String {
    format!(
        "the Docker network {name} was made before pinned addresses; remove it while no sandbox \
         exists, and Corral makes it again"
    )
}

async fn make(docker: &Docker, name: &str, configured: Option<Ipv4Net>) -> Result<()> {
    let mut tries = 0;
    loop {
        let subnet = match configured {
            Some(subnet) => subnet,
            None => free_subnet(docker, name).await?,
        };
        tries += 1;
        match docker.create_network(request(name, subnet)).await {
            Ok(_) => {
                info!(network = name, %subnet, "created the network sandboxes join");
                return Ok(());
            }
            // Another network can take the subnet between its probe's removal and this.
            Err(_) if configured.is_none() && tries < TRIES => {}
            Err(err) => {
                return Err(Error::internal(
                    format!("create the Docker network {name}"),
                    err,
                ));
            }
        }
    }
}

/// The subnet Docker's default pool gives a network made for it and removed at once.
async fn free_subnet(docker: &Docker, name: &str) -> Result<Ipv4Net> {
    let probe = format!("{name}-subnet");
    remove(docker, &probe).await?;
    let made = NetworkCreateRequest {
        name: probe.clone(),
        labels: Some(HashMap::from([(MANAGED_BY.to_owned(), MANAGER.to_owned())])),
        ..NetworkCreateRequest::default()
    };
    docker
        .create_network(made)
        .await
        .map_err(|err| Error::internal(format!("create the Docker network {probe}"), err))?;
    let inspected = docker
        .inspect_network(&probe, None)
        .await
        .map_err(|err| Error::internal(format!("inspect the Docker network {probe}"), err));
    remove(docker, &probe).await?;
    chosen_subnet(&inspected?)
}

async fn remove(docker: &Docker, name: &str) -> Result<()> {
    match docker.remove_network(name).await {
        Err(err) if !is_not_found(&err) => Err(Error::internal(
            format!("remove the Docker network {name}"),
            err,
        )),
        _ => Ok(()),
    }
}

pub(crate) fn request(name: &str, subnet: Ipv4Net) -> NetworkCreateRequest {
    NetworkCreateRequest {
        name: name.to_owned(),
        labels: Some(HashMap::from([
            (MANAGED_BY.to_owned(), MANAGER.to_owned()),
            (PINNED_SUBNET.to_owned(), "true".to_owned()),
        ])),
        ipam: Some(Ipam {
            config: Some(vec![IpamConfig {
                subnet: Some(subnet.to_string()),
                ..IpamConfig::default()
            }]),
            ..Ipam::default()
        }),
        ..NetworkCreateRequest::default()
    }
}

/// Whether Corral made the network with a subnet of its own.
pub(crate) fn pins(network: &NetworkInspect) -> bool {
    network
        .labels
        .as_ref()
        .and_then(|labels| labels.get(PINNED_SUBNET))
        .is_some_and(|value| value == "true")
}

fn chosen_subnet(network: &NetworkInspect) -> Result<Ipv4Net> {
    pinning::ipv4_config(network)
        .map(|(subnet, _)| subnet)
        .ok_or_else(|| {
            let name = network.name.as_deref().unwrap_or("");
            Error::internal(format!("the Docker network {name}"), "has no IPv4 subnet")
        })
}

#[cfg(test)]
mod tests {
    use bollard::models::NetworkInspect;
    use ipnet::Ipv4Net;
    use serde_json::json;

    use super::{chosen_subnet, pins, request};

    #[test]
    fn corral_makes_its_network_with_the_subnet_and_says_it_pins() {
        let subnet: Ipv4Net = "10.213.7.0/24".parse().unwrap();
        let made = serde_json::to_value(request("corral-sandboxes", subnet)).unwrap();
        assert_eq!(
            made,
            json!({
                "Name": "corral-sandboxes",
                "Labels": {
                    "app.kubernetes.io/managed-by": "corral",
                    "corral.adamaq01.fr/pinned-subnet": "true",
                },
                "IPAM": {"Config": [{"Subnet": "10.213.7.0/24"}]},
            })
        );
        let inspected: NetworkInspect = serde_json::from_value(made).unwrap();
        assert!(pins(&inspected));
    }

    #[test]
    fn a_network_without_the_label_does_not_pin() {
        let earlier: NetworkInspect = serde_json::from_value(json!({
            "Name": "corral-sandboxes",
            "Labels": {"app.kubernetes.io/managed-by": "corral"},
            "IPAM": {"Config": [{"Subnet": "172.18.0.0/16", "Gateway": "172.18.0.1"}]},
        }))
        .unwrap();
        assert!(!pins(&earlier));
        let unlabelled: NetworkInspect =
            serde_json::from_value(json!({"Name": "corral-sandboxes"})).unwrap();
        assert!(!pins(&unlabelled));
    }

    #[test]
    fn the_subnet_docker_chose_is_the_ipv4_one() {
        let probe: NetworkInspect = serde_json::from_value(json!({
            "Name": "corral-sandboxes-subnet",
            "IPAM": {"Config": [
                {"Subnet": "fd00:1::/64", "Gateway": "fd00:1::1"},
                {"Subnet": "172.19.0.0/16", "Gateway": "172.19.0.1"},
            ]},
        }))
        .unwrap();
        assert_eq!(
            chosen_subnet(&probe).unwrap(),
            "172.19.0.0/16".parse::<Ipv4Net>().unwrap()
        );
        let none: NetworkInspect =
            serde_json::from_value(json!({"Name": "corral-sandboxes-subnet"})).unwrap();
        assert!(chosen_subnet(&none).is_err());
    }
}
