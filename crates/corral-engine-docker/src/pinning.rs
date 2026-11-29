use std::collections::BTreeSet;
use std::net::Ipv4Addr;

use bollard::models::NetworkInspect;
use corral_core::{Error, Result};
use ipnet::Ipv4Net;

/// The lowest address of the network's IPv4 subnet that is not its gateway, not held by a
/// container on the network now, and not in `pinned`.
pub(crate) fn lowest_free(network: &NetworkInspect, pinned: &[Ipv4Addr]) -> Result<Ipv4Addr> {
    let name = network.name.as_deref().unwrap_or("");
    let (subnet, gateway) = ipv4_config(network).ok_or_else(|| {
        Error::internal(format!("the Docker network {name}"), "has no IPv4 subnet")
    })?;
    let held = network
        .containers
        .iter()
        .flatten()
        .filter_map(|(_, endpoint)| {
            let address = endpoint.ipv4_address.as_deref()?;
            address.split('/').next()?.parse().ok()
        });
    let taken: BTreeSet<Ipv4Addr> = held.chain(gateway).chain(pinned.iter().copied()).collect();
    subnet
        .hosts()
        .find(|address| !taken.contains(address))
        .ok_or_else(|| {
            Error::LimitReached(format!(
                "every address of {subnet} on the Docker network {name} is taken"
            ))
        })
}

/// The network's IPv4 subnet and its gateway, when Docker reports one.
pub(crate) fn ipv4_config(network: &NetworkInspect) -> Option<(Ipv4Net, Option<Ipv4Addr>)> {
    network
        .ipam
        .as_ref()
        .and_then(|ipam| ipam.config.as_ref())
        .into_iter()
        .flatten()
        .find_map(|config| {
            let subnet: Ipv4Net = config.subnet.as_deref()?.parse().ok()?;
            let gateway = config.gateway.as_deref().and_then(|g| g.parse().ok());
            Some((subnet, gateway))
        })
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use bollard::models::NetworkInspect;
    use corral_core::Error;
    use serde_json::{Value, json};

    use super::lowest_free;

    fn network(config: &Value, holders: &[&str]) -> NetworkInspect {
        let containers: serde_json::Map<String, Value> = holders
            .iter()
            .enumerate()
            .map(|(n, address)| (format!("c{n}"), json!({"IPv4Address": address})))
            .collect();
        serde_json::from_value(json!({
            "Name": "corral-sandboxes",
            "IPAM": {"Driver": "default", "Config": config},
            "Containers": containers,
        }))
        .unwrap()
    }

    fn bridge(holders: &[&str]) -> NetworkInspect {
        network(
            &json!([{"Subnet": "172.19.0.0/16", "Gateway": "172.19.0.1"}]),
            holders,
        )
    }

    #[test]
    fn the_lowest_address_free_of_the_gateway_the_holders_and_the_pins_is_given() {
        let free =
            |holders: &[&str], pinned: &[Ipv4Addr]| lowest_free(&bridge(holders), pinned).unwrap();
        assert_eq!(free(&[], &[]), Ipv4Addr::new(172, 19, 0, 2));
        assert_eq!(
            free(&["172.19.0.2/16", "172.19.0.4/16"], &[]),
            Ipv4Addr::new(172, 19, 0, 3)
        );
        assert_eq!(
            free(
                &["172.19.0.2/16", "172.19.0.4/16"],
                &[Ipv4Addr::new(172, 19, 0, 3), Ipv4Addr::new(172, 19, 0, 9)]
            ),
            Ipv4Addr::new(172, 19, 0, 5)
        );
    }

    #[test]
    fn the_ipv4_subnet_of_a_dual_stack_network_is_the_one_used() {
        let dual = network(
            &json!([
                {"Subnet": "fd00:1::/64", "Gateway": "fd00:1::1"},
                {"Subnet": "10.20.0.0/24", "Gateway": "10.20.0.1"},
            ]),
            &[],
        );
        assert_eq!(
            lowest_free(&dual, &[]).unwrap(),
            Ipv4Addr::new(10, 20, 0, 2)
        );
    }

    #[test]
    fn a_network_without_an_ipv4_subnet_or_a_free_address_gives_none() {
        let v6 = network(&json!([{"Subnet": "fd00:1::/64"}]), &[]);
        assert!(matches!(lowest_free(&v6, &[]), Err(Error::Internal { .. })));
        let full = network(
            &json!([{"Subnet": "10.20.0.0/30", "Gateway": "10.20.0.1"}]),
            &["10.20.0.2/30"],
        );
        assert!(matches!(
            lowest_free(&full, &[]),
            Err(Error::LimitReached(message))
                if message == "every address of 10.20.0.0/30 on the Docker network corral-sandboxes is taken"
        ));
    }
}
