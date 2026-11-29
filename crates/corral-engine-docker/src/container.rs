use std::collections::HashMap;
use std::fmt::Write;
use std::net::{IpAddr, Ipv4Addr};

use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, EndpointIpamConfig, EndpointSettings,
    HostConfig, Mount, MountTypeEnum, NetworkingConfig, PortBinding, RestartPolicy,
    RestartPolicyNameEnum, VolumeCreateRequest,
};
use corral_core::domain::{Port, ReachRequest, Reached, SandboxId};
use corral_core::ports::labels::{MANAGED_BY, OWNER, SANDBOX};
use corral_core::ports::{SandboxSpec, labels};
use corral_core::{Error, Result};
use sha2::{Digest, Sha256};

use crate::ConnectorResources;

const LABEL_DOMAIN: &str = "corral.adamaq01.fr/";
const DEFINITION: &str = "corral.adamaq01.fr/definition";
/// The address on the engine's network a sandbox's container is pinned to, which a remake keeps.
const PRIVATE_ADDRESS: &str = "corral.adamaq01.fr/private-address";

const HOME: &str = "/home/sandbox";
const OVERLAY: &str = "/opt/corral";
// The image's own entrypoint never runs: root at start runs only the overlay's static code.
const ENTRYPOINT: [&str; 4] = [
    "/opt/corral/bin/tini",
    "--",
    "/opt/corral/bin/corral-init",
    "docker",
];
const ROOT: &str = "0:0";
const CONNECTOR_ENTRYPOINT: [&str; 4] = ["/bin/tini", "--", "/bin/corral", "connector"];
/// Where the connector reads the sandbox's own token file.
pub(crate) const CONNECTOR_FILE: &str = "/etc/corral/sandbox.json";
/// The weight Docker gives a container that asks for a whole CPU.
const SHARES_PER_CPU: u64 = 1024;
/// A tmpfs, so empty at every start, where `corral-init` marks the sandbox ready for sessions.
pub(crate) const RUN_DIR: &str = "/run/corral";
const NANOS_PER_MILLI: u64 = 1_000_000;

pub(crate) fn name(id: &SandboxId) -> String {
    format!("corral-{}", id.0)
}

/// Where a recreate makes the new container before it takes the sandbox's name.
pub(crate) fn replacement_name(id: &SandboxId) -> String {
    format!("{}-next", name(id))
}

pub(crate) fn connector_name(id: &SandboxId) -> String {
    format!("{}-connector", name(id))
}

pub(crate) fn volume_name(id: &SandboxId) -> String {
    format!("corral-home-{}", id.0)
}

pub(crate) fn volume(id: &SandboxId, spec: &SandboxSpec) -> VolumeCreateRequest {
    VolumeCreateRequest {
        name: Some(volume_name(id)),
        labels: Some(identity_labels(id, spec)),
        ..VolumeCreateRequest::default()
    }
}

/// What a sandbox's container is made from that stays with the sandbox. The rest comes from the
/// engine as it is when the container is made.
pub(crate) struct Definition {
    identity: HashMap<String, String>,
    pub(crate) image: String,
    nano_cpus: i64,
    memory: i64,
    pub(crate) reach: Option<ReachRequest>,
    /// None for a container that is not pinned.
    pub(crate) address: Option<Ipv4Addr>,
}

impl Definition {
    pub(crate) fn new(
        id: &SandboxId,
        spec: &SandboxSpec,
        address: Option<Ipv4Addr>,
    ) -> Result<Self> {
        let limits = &spec.resources;
        Ok(Self {
            identity: identity_labels(id, spec),
            image: spec.image.clone(),
            nano_cpus: docker_quantity(limits.cpu_millis.limit().checked_mul(NANOS_PER_MILLI))?,
            memory: docker_quantity(Some(limits.memory_bytes.limit()))?,
            reach: spec.reach.clone(),
            address,
        })
    }

    /// The definition `container` was made from, read back from it.
    pub(crate) fn recorded(id: &SandboxId, container: &ContainerInspectResponse) -> Result<Self> {
        let unreadable = |what: &str| {
            Error::internal(format!("container {}", name(id)), format!("has no {what}"))
        };
        let config = container
            .config
            .as_ref()
            .ok_or_else(|| unreadable("config"))?;
        let host = container
            .host_config
            .as_ref()
            .ok_or_else(|| unreadable("host config"))?;
        Ok(Self {
            identity: identity_of(container),
            image: config.image.clone().ok_or_else(|| unreadable("image"))?,
            nano_cpus: host.nano_cpus.ok_or_else(|| unreadable("CPU limit"))?,
            memory: host.memory.ok_or_else(|| unreadable("memory limit"))?,
            reach: ReachRequest::new(published(container)).ok(),
            address: config.labels.as_ref().and_then(pinned),
        })
    }
}

/// What a sandbox's container runs on besides its definition: the engine's network, the image ID
/// of the overlay it mounts, and the host address its reach publishes its ports on.
pub(crate) struct Wiring<'a> {
    pub(crate) network: &'a str,
    pub(crate) overlay: &'a str,
    pub(crate) host_address: IpAddr,
}

/// Variables stay out of the container's config, which `docker inspect` shows, and arrive with
/// the session files before each start. A label records a digest of the rest, the overlay's image
/// ID included, by which a start tells a container the engine would now make differently.
pub(crate) fn body(
    id: &SandboxId,
    definition: &Definition,
    wiring: &Wiring,
) -> ContainerCreateBody {
    let mut labels = definition.identity.clone();
    if let Some(address) = definition.address {
        labels.insert(PRIVATE_ADDRESS.to_owned(), address.to_string());
    }
    let pinned_on = |address: &Ipv4Addr| NetworkingConfig {
        endpoints_config: Some(HashMap::from([(
            wiring.network.to_owned(),
            EndpointSettings {
                ipam_config: Some(EndpointIpamConfig {
                    ipv4_address: Some(address.to_string()),
                    ..EndpointIpamConfig::default()
                }),
                ..EndpointSettings::default()
            },
        )])),
    };
    let ports = definition.reach.as_ref().map(ReachRequest::ports);
    let published_on = |port: &Port| PortBinding {
        host_ip: Some(wiring.host_address.to_string()),
        host_port: Some(port.number().to_string()),
    };
    let host_config = HostConfig {
        mounts: Some(vec![
            Mount {
                target: Some(HOME.to_owned()),
                source: Some(volume_name(id)),
                typ: Some(MountTypeEnum::VOLUME),
                ..Mount::default()
            },
            Mount {
                target: Some(OVERLAY.to_owned()),
                source: Some(wiring.overlay.to_owned()),
                typ: Some(MountTypeEnum::IMAGE),
                read_only: Some(true),
                ..Mount::default()
            },
        ]),
        tmpfs: Some(HashMap::from([(
            RUN_DIR.to_owned(),
            "mode=0755".to_owned(),
        )])),
        network_mode: Some(wiring.network.to_owned()),
        restart_policy: Some(RestartPolicy {
            name: Some(RestartPolicyNameEnum::NO),
            maximum_retry_count: None,
        }),
        nano_cpus: Some(definition.nano_cpus),
        memory: Some(definition.memory),
        port_bindings: ports.map(|ports| {
            ports
                .iter()
                .map(|port| (port.to_string(), Some(vec![published_on(port)])))
                .collect()
        }),
        ..HostConfig::default()
    };
    digested(ContainerCreateBody {
        image: Some(definition.image.clone()),
        user: Some(ROOT.to_owned()),
        entrypoint: Some(ENTRYPOINT.map(ToOwned::to_owned).to_vec()),
        exposed_ports: ports.map(|ports| ports.iter().map(ToString::to_string).collect()),
        labels: Some(labels),
        host_config: Some(host_config),
        networking_config: definition.address.as_ref().map(pinned_on),
        ..ContainerCreateBody::default()
    })
}

/// The address the labels pin a sandbox's container to.
pub(crate) fn pinned(labels: &HashMap<String, String>) -> Option<Ipv4Addr> {
    labels.get(PRIVATE_ADDRESS)?.parse().ok()
}

/// The sandbox's private address, the one its container is pinned to. It answers on every port
/// the sandbox listens on.
pub(crate) fn private_address(container: &ContainerInspectResponse) -> Result<Ipv4Addr> {
    container
        .config
        .as_ref()
        .and_then(|config| config.labels.as_ref())
        .and_then(pinned)
        .ok_or_else(|| {
            Error::Invalid(
                "this sandbox needs a restart before it gets a private address".to_owned(),
            )
        })
}

/// The connector beside a sandbox, outside the sandbox's size: the overlay image's
/// `corral connector` without any capability, in the network namespace of the sandbox's
/// container `sandbox`. Docker records the namespace it joins by the container's ID, which this
/// names too, so that a remade sandbox remakes its connector.
pub(crate) fn connector_body(
    sandbox: &ContainerInspectResponse,
    overlay: &str,
    resources: &ConnectorResources,
) -> Result<ContainerCreateBody> {
    let sandbox_id = sandbox.id.as_deref().ok_or_else(|| {
        Error::internal("the sandbox's container", "has no ID to join its network")
    })?;
    let shares = resources.cpu_request.get().saturating_mul(SHARES_PER_CPU) / 1000;
    let host_config = HostConfig {
        network_mode: Some(format!("container:{sandbox_id}")),
        cap_drop: Some(vec!["ALL".to_owned()]),
        restart_policy: Some(RestartPolicy {
            name: Some(RestartPolicyNameEnum::NO),
            maximum_retry_count: None,
        }),
        cpu_shares: Some(docker_quantity(Some(shares))?),
        memory_reservation: Some(docker_quantity(Some(resources.memory_request.get()))?),
        memory: Some(docker_quantity(Some(resources.memory_limit.get()))?),
        ..HostConfig::default()
    };
    Ok(digested(ContainerCreateBody {
        image: Some(overlay.to_owned()),
        user: Some(ROOT.to_owned()),
        entrypoint: Some(CONNECTOR_ENTRYPOINT.map(ToOwned::to_owned).to_vec()),
        labels: Some(identity_of(sandbox)),
        host_config: Some(host_config),
        ..ContainerCreateBody::default()
    }))
}

fn digested(mut body: ContainerCreateBody) -> ContainerCreateBody {
    let digest = digest(&body);
    body.labels
        .get_or_insert_default()
        .insert(DEFINITION.to_owned(), digest);
    body
}

/// Whether `container` was made from `body` and the image `image_id`.
pub(crate) fn is_made_from(
    container: &ContainerInspectResponse,
    body: &ContainerCreateBody,
    image_id: &str,
) -> bool {
    let made_from = container
        .config
        .as_ref()
        .and_then(|config| config.labels.as_ref()?.get(DEFINITION));
    made_from.is_some()
        && made_from
            == body
                .labels
                .as_ref()
                .and_then(|labels| labels.get(DEFINITION))
        && container.image.as_deref() == Some(image_id)
}

// serde_json sorts object keys, so the labels' order leaves the digest alone.
fn digest(body: &ContainerCreateBody) -> String {
    let value = serde_json::to_value(body).expect("a container body always serializes");
    Sha256::digest(value.to_string().as_bytes())
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Whether the container has the directory where `corral-init` marks it ready, which one made by
/// a Corral from before sessions went through the overlay's `corral-sshd` lacks.
pub(crate) fn marks_readiness(container: &ContainerInspectResponse) -> bool {
    container
        .host_config
        .as_ref()
        .and_then(|host| host.tmpfs.as_ref())
        .is_some_and(|tmpfs| tmpfs.contains_key(RUN_DIR))
}

/// The ports the container publishes on the host, in order.
pub(crate) fn published(container: &ContainerInspectResponse) -> Vec<Port> {
    let mut ports: Vec<Port> = bindings(container)
        .filter_map(|(key, _)| Port::parse(key).ok())
        .collect();
    ports.sort_unstable();
    ports
}

/// The reach the container was made with, its address unknown when its ports are published on
/// every address of the host.
pub(crate) fn reached(container: &ContainerInspectResponse) -> Option<Reached> {
    let ports = published(container);
    if ports.is_empty() {
        return None;
    }
    let address = bindings(container)
        .flat_map(|(_, on)| on.iter().flatten())
        .find_map(|binding| binding.host_ip.as_deref()?.parse::<IpAddr>().ok())
        .filter(|address| !address.is_unspecified());
    Some(Reached { address, ports })
}

fn bindings(
    container: &ContainerInspectResponse,
) -> impl Iterator<Item = (&String, &Option<Vec<PortBinding>>)> {
    container
        .host_config
        .as_ref()
        .and_then(|host| host.port_bindings.as_ref())
        .into_iter()
        .flatten()
}

/// The sandbox the labels name, as its SSH username writes it.
pub(crate) fn sandbox_named(labels: &HashMap<String, String>) -> String {
    let label = |key: &str| labels.get(key).map_or("", String::as_str);
    format!("{}.{}", label(SANDBOX), label(OWNER))
}

fn identity_labels(id: &SandboxId, spec: &SandboxSpec) -> HashMap<String, String> {
    labels::of(id, spec).into_iter().collect()
}

/// The identity labels `container` was made with. Docker adds the image's labels to the
/// container's.
fn identity_of(container: &ContainerInspectResponse) -> HashMap<String, String> {
    let labels = container
        .config
        .as_ref()
        .and_then(|config| config.labels.as_ref());
    labels
        .into_iter()
        .flatten()
        .filter(|(key, _)| {
            (key.as_str() == MANAGED_BY || key.starts_with(LABEL_DOMAIN))
                && ![DEFINITION, PRIVATE_ADDRESS].contains(&key.as_str())
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn docker_quantity(value: Option<u64>) -> Result<i64> {
    value
        .and_then(|value| i64::try_from(value).ok())
        .ok_or_else(|| Error::Invalid("a resource limit is too large for Docker".to_owned()))
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::num::NonZeroU64;

    use bollard::models::{
        ContainerConfig, ContainerCreateBody, ContainerInspectResponse, MountTypeEnum,
        RestartPolicyNameEnum,
    };
    use corral_core::Error;
    use corral_core::domain::{
        Allocation, Handle, Port, ReachRequest, Reached, Resources, SandboxId, SandboxName, UserId,
    };
    use corral_core::ports::SandboxSpec;

    use super::{
        Definition, Wiring, body, connector_body, is_made_from, marks_readiness, name,
        private_address, reached, replacement_name, sandbox_named, volume, volume_name,
    };
    use crate::ConnectorResources;

    const NETWORK: &str = "corral-sandboxes";
    const ADDRESS: Ipv4Addr = Ipv4Addr::new(172, 19, 0, 5);
    const PINNED: &str = "corral.adamaq01.fr/private-address";
    const HOST: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10));
    const WIRING: Wiring = Wiring {
        network: NETWORK,
        overlay: "sha256:overlay-one",
        host_address: HOST,
    };

    fn spec() -> SandboxSpec {
        SandboxSpec {
            owner: Handle::parse("adam").unwrap(),
            user: UserId(uuid::Uuid::nil()),
            name: SandboxName::parse("main").unwrap(),
            image: "ghcr.io/adamaq01/corral-sandbox:1.0".to_owned(),
            resources: Resources {
                cpu_millis: Allocation::new(500, 1500).unwrap(),
                memory_bytes: Allocation::new(1 << 30, 4 << 30).unwrap(),
                home_bytes: NonZeroU64::new(10 << 30).unwrap(),
            },
            reach: None,
            connector: false,
        }
    }

    fn id() -> SandboxId {
        SandboxId("sbx-0123456789ab".to_owned())
    }

    fn definition() -> Definition {
        Definition::new(&id(), &spec(), Some(ADDRESS)).unwrap()
    }

    /// The container Docker makes from `body`, which also carries the image's env and labels.
    fn made(body: &ContainerCreateBody, image_id: &str) -> ContainerInspectResponse {
        let mut env = body.env.clone().unwrap_or_default();
        env.push("PATH=/usr/bin".to_owned());
        let mut labels = body.labels.clone().unwrap();
        labels.insert(
            "org.opencontainers.image.version".to_owned(),
            "24.04".to_owned(),
        );
        ContainerInspectResponse {
            image: Some(image_id.to_owned()),
            config: Some(ContainerConfig {
                image: body.image.clone(),
                env: Some(env),
                labels: Some(labels),
                ..ContainerConfig::default()
            }),
            host_config: body.host_config.clone(),
            ..ContainerInspectResponse::default()
        }
    }

    #[test]
    fn container_wires_volume_overlay_run_dir_network_and_labels() {
        let body = body(&id(), &definition(), &WIRING);

        assert_eq!(name(&id()), "corral-sbx-0123456789ab");
        assert_eq!(replacement_name(&id()), "corral-sbx-0123456789ab-next");
        assert_eq!(volume_name(&id()), "corral-home-sbx-0123456789ab");
        assert_eq!(
            body.image.as_deref(),
            Some("ghcr.io/adamaq01/corral-sandbox:1.0")
        );
        assert_eq!(
            body.env, None,
            "variables never sit in the container's config"
        );
        assert_eq!(body.user.as_deref(), Some("0:0"));
        assert_eq!(
            body.entrypoint.clone().unwrap(),
            [
                "/opt/corral/bin/tini",
                "--",
                "/opt/corral/bin/corral-init",
                "docker"
            ]
        );
        assert_eq!(body.cmd, None);
        let host = body.host_config.clone().unwrap();
        let mounts = host.mounts.unwrap();
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[0].typ, Some(MountTypeEnum::VOLUME));
        assert_eq!(
            mounts[0].source.as_deref(),
            Some("corral-home-sbx-0123456789ab")
        );
        assert_eq!(mounts[0].target.as_deref(), Some("/home/sandbox"));
        assert_eq!(mounts[1].typ, Some(MountTypeEnum::IMAGE));
        assert_eq!(mounts[1].source.as_deref(), Some("sha256:overlay-one"));
        assert_eq!(mounts[1].target.as_deref(), Some("/opt/corral"));
        assert_eq!(mounts[1].read_only, Some(true));
        assert_eq!(
            host.tmpfs.clone().unwrap()["/run/corral"],
            "mode=0755",
            "emptied at every start"
        );
        assert_eq!(host.network_mode.as_deref(), Some(NETWORK));
        assert_eq!(
            host.restart_policy.unwrap().name,
            Some(RestartPolicyNameEnum::NO)
        );
        assert_eq!(host.nano_cpus, Some(1_500_000_000));
        assert_eq!(host.memory, Some(4 * 1024 * 1024 * 1024));
        let labels = body.labels.clone().unwrap();
        for (key, value) in [
            ("app.kubernetes.io/managed-by", "corral"),
            ("corral.adamaq01.fr/sandbox-id", "sbx-0123456789ab"),
            ("corral.adamaq01.fr/owner", "adam"),
            ("corral.adamaq01.fr/sandbox", "main"),
        ] {
            assert_eq!(labels.get(key).map(String::as_str), Some(value), "{key}");
        }
        assert_eq!(labels["corral.adamaq01.fr/definition"].len(), 64);
        assert!(marks_readiness(&made(&body, "sha256:one")));
    }

    #[test]
    fn a_container_is_pinned_to_its_private_address_which_a_remake_keeps() {
        let original = body(&id(), &definition(), &WIRING);
        let endpoints = original
            .networking_config
            .clone()
            .and_then(|config| config.endpoints_config)
            .unwrap();
        assert_eq!(
            endpoints[NETWORK]
                .ipam_config
                .as_ref()
                .and_then(|ipam| ipam.ipv4_address.as_deref()),
            Some("172.19.0.5")
        );
        let mut container = made(&original, "sha256:one");
        assert_eq!(private_address(&container).unwrap(), ADDRESS);

        let recorded = Definition::recorded(&id(), &container).unwrap();
        assert!(is_made_from(
            &container,
            &body(&id(), &recorded, &WIRING),
            "sha256:one"
        ));
        let elsewhere =
            Definition::new(&id(), &spec(), Some(Ipv4Addr::new(172, 19, 0, 6))).unwrap();
        assert!(!is_made_from(
            &container,
            &body(&id(), &elsewhere, &WIRING),
            "sha256:one"
        ));

        container.id = Some("0123abcd".to_owned());
        let connector =
            connector_body(&container, "sha256:overlay", &ConnectorResources::default()).unwrap();
        assert!(!connector.labels.unwrap().contains_key(PINNED));
        let host = connector.host_config.unwrap();
        assert_eq!(
            (host.cap_add, host.cap_drop),
            (None, Some(vec!["ALL".to_owned()])),
            "the connector has no capability"
        );
    }

    #[test]
    fn a_container_made_before_pinning_needs_a_restart_for_a_private_address() {
        let mut container = made(&body(&id(), &definition(), &WIRING), "sha256:one");
        let labels = container.config.as_mut().unwrap().labels.as_mut().unwrap();
        labels.remove(PINNED);
        assert!(matches!(
            private_address(&container),
            Err(Error::Invalid(message))
                if message == "this sandbox needs a restart before it gets a private address"
        ));
    }

    #[test]
    fn a_container_from_before_the_run_dir_does_not_mark_its_readiness() {
        let mut container = made(&body(&id(), &definition(), &WIRING), "sha256:one");
        container.host_config.as_mut().unwrap().tmpfs = None;
        assert!(!marks_readiness(&container));
    }

    #[test]
    fn a_container_reads_back_as_the_definition_it_was_made_from() {
        let original = body(&id(), &definition(), &WIRING);
        let container = made(&original, "sha256:one");

        let recorded = Definition::recorded(&id(), &container).unwrap();
        let again = body(&id(), &recorded, &WIRING);

        assert_eq!(
            serde_json::to_value(&again).unwrap(),
            serde_json::to_value(&original).unwrap(),
            "the same body, the image's labels left out, whatever order the labels come in"
        );
        assert!(is_made_from(&container, &again, "sha256:one"));
    }

    #[test]
    fn a_changed_engine_image_or_overlay_makes_the_container_stale() {
        let original = body(&id(), &definition(), &WIRING);
        let container = made(&original, "sha256:one");
        let recorded = Definition::recorded(&id(), &container).unwrap();
        let elsewhere = Wiring {
            network: "elsewhere",
            ..WIRING
        };
        let newer_overlay = Wiring {
            overlay: "sha256:overlay-two",
            ..WIRING
        };

        assert!(!is_made_from(&container, &original, "sha256:two"));
        assert!(!is_made_from(
            &container,
            &body(&id(), &recorded, &elsewhere),
            "sha256:one"
        ));
        let recorded = Definition::recorded(&id(), &container).unwrap();
        assert!(!is_made_from(
            &container,
            &body(&id(), &recorded, &newer_overlay),
            "sha256:one"
        ));

        let mut unrecorded = container.clone();
        let labels = unrecorded.config.as_mut().unwrap().labels.as_mut().unwrap();
        labels.remove("corral.adamaq01.fr/definition");
        assert!(!is_made_from(&unrecorded, &original, "sha256:one"));
    }

    #[test]
    fn a_changed_spec_makes_the_container_stale() {
        let original = body(&id(), &definition(), &WIRING);
        let container = made(&original, "sha256:one");
        let mut changed = spec();
        changed.image = "ghcr.io/adamaq01/corral-sandbox:2.0".to_owned();
        changed.resources.memory_bytes = Allocation::new(1 << 30, 8 << 30).unwrap();

        let again = body(
            &id(),
            &Definition::new(&id(), &changed, Some(ADDRESS)).unwrap(),
            &WIRING,
        );

        assert!(!is_made_from(&container, &again, "sha256:one"));
        assert_eq!(
            again.image.as_deref(),
            Some("ghcr.io/adamaq01/corral-sandbox:2.0")
        );
        assert_eq!(again.host_config.unwrap().memory, Some(8 << 30));
        assert!(is_made_from(
            &container,
            &body(
                &id(),
                &Definition::new(&id(), &spec(), Some(ADDRESS)).unwrap(),
                &WIRING
            ),
            "sha256:one"
        ));
    }

    fn port(text: &str) -> Port {
        Port::parse(text).unwrap()
    }

    #[test]
    fn a_reach_publishes_each_port_on_the_host_address_and_reads_back() {
        let plain = made(&body(&id(), &definition(), &WIRING), "sha256:one");
        assert_eq!(
            reached(&plain),
            None,
            "a sandbox without reach publishes nothing"
        );
        let asked = SandboxSpec {
            reach: Some(ReachRequest::new(vec![port("9000/udp"), port("8080/tcp")]).unwrap()),
            ..spec()
        };
        let original = body(
            &id(),
            &Definition::new(&id(), &asked, Some(ADDRESS)).unwrap(),
            &WIRING,
        );
        let container = made(&original, "sha256:one");

        assert_eq!(
            reached(&container),
            Some(Reached {
                address: Some(HOST),
                ports: vec![port("8080/tcp"), port("9000/udp")],
            })
        );
        let recorded = Definition::recorded(&id(), &container).unwrap();
        assert!(is_made_from(
            &container,
            &body(&id(), &recorded, &WIRING),
            "sha256:one"
        ));
        assert!(
            !is_made_from(
                &container,
                &body(&id(), &definition(), &WIRING),
                "sha256:one"
            ),
            "a removed reach remakes the container"
        );

        let everywhere = Wiring {
            host_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            ..WIRING
        };
        let anywhere = body(&id(), &recorded, &everywhere);
        assert!(!is_made_from(&container, &anywhere, "sha256:one"));
        let address = reached(&made(&anywhere, "sha256:one")).unwrap().address;
        assert_eq!(
            address, None,
            "published on every address, it has none of its own"
        );
    }

    #[test]
    fn a_holder_is_named_as_its_ssh_username_writes_it() {
        let labels = body(&id(), &definition(), &WIRING).labels.unwrap();
        assert_eq!(sandbox_named(&labels), "main.adam");
    }

    #[test]
    fn a_container_without_its_limits_cannot_be_read_back() {
        let mut container = made(&body(&id(), &definition(), &WIRING), "sha256:one");
        container.host_config.as_mut().unwrap().memory = None;
        assert!(Definition::recorded(&id(), &container).is_err());
    }

    #[test]
    fn volume_carries_the_sandbox_identity() {
        let volume = volume(&id(), &spec());
        assert_eq!(volume.name.as_deref(), Some("corral-home-sbx-0123456789ab"));
        let labels = volume.labels.unwrap();
        assert_eq!(labels["app.kubernetes.io/managed-by"], "corral");
        assert_eq!(labels["corral.adamaq01.fr/sandbox-id"], "sbx-0123456789ab");
        assert_eq!(labels["corral.adamaq01.fr/owner"], "adam");
        assert_eq!(labels["corral.adamaq01.fr/sandbox"], "main");
    }
}
