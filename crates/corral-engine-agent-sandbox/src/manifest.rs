use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use corral_core::domain::{
    Allocation, HomeFiles, Port, ReachRequest, Reached, Resources, SandboxId,
};
use corral_core::ports::home_staging::{self, Staged};
use corral_core::ports::{SANDBOX_FILE, SandboxSpec, VariableMap};
use corral_core::ports::{labels, session_env};
use corral_core::{Error, Result};
use k8s_openapi::ByteString;
use k8s_openapi::api::core::v1::{
    Capabilities, Container, EmptyDirVolumeSource, EnvVar, ImageVolumeSource, LocalObjectReference,
    PersistentVolumeClaimSpec, PersistentVolumeClaimTemplate, PodSecurityContext, PodSpec,
    PodTemplateSpec, ResourceRequirements, Secret, SecretVolumeSource, SecurityContext, Service,
    ServicePort, ServiceSpec, Volume, VolumeMount, VolumeResourceRequirements,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::Resource;
use secrecy::ExposeSecret;

use crate::crd::{self, FailedPodPolicy, OperatingMode, Sandbox};
use crate::{AgentSandboxConfig, ReachConfig};

pub const CONTAINER: &str = "sandbox";
pub const CONNECTOR: &str = "connector";

const SANDBOX_UID: i64 = 1000;
const ROOT: i64 = 0;
const HOME_VOLUME: &str = "home";
const HOME_PATH: &str = "/home/sandbox";
const OVERLAY_VOLUME: &str = "corral-overlay";
const OVERLAY_PATH: &str = "/opt/corral";
const CORRAL_INIT: &str = "/opt/corral/bin/corral-init";
const TINI: &str = "/opt/corral/bin/tini";
const HOME_FILES_VOLUME: &str = "home-files";
const SESSION_ENV_VOLUME: &str = "session-env";
/// The home files Secret's key that holds the sandbox file again, for the connector.
const CONNECTOR_KEY: &str = "sandbox.json";
const CONNECTOR_FILE: &str = "/etc/corral/sandbox.json";
const CONNECTOR_COMMAND: [&str; 4] = ["/bin/tini", "--", "/bin/corral", "connector"];
/// Where the init container writes the account files the sandbox container mounts.
const ACCOUNTS_VOLUME: &str = "corral-accounts";
const ACCOUNTS_PATH: &str = "/run/corral-accounts";
const ACCOUNT_FILES: [(&str, &str); 5] = [
    ("passwd", "/etc/passwd"),
    ("group", "/etc/group"),
    ("shadow", "/etc/shadow"),
    ("sudoers", "/etc/sudoers.d/corral-sandbox"),
    ("profile.sh", "/etc/profile.d/corral.sh"),
];
/// For the container's own processes; a session's environment comes from sshd.
const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/opt/corral/bin:/opt/corral/fallback";
// Kubernetes refuses a Secret whose data is larger.
const SECRET_LIMIT: usize = 1 << 20;
const ADDRESS_POOL: &str = "metallb.io/address-pool";

#[must_use]
pub fn secret_name(id: &SandboxId) -> String {
    format!("{}-env", id.0)
}

/// The claim agent-sandbox makes for the home volume, named after its template and the Sandbox.
#[must_use]
pub fn home_claim_name(id: &SandboxId) -> String {
    format!("{HOME_VOLUME}-{}", id.0)
}

#[must_use]
pub fn home_secret_name(id: &SandboxId) -> String {
    format!("{}-home", id.0)
}

#[must_use]
pub fn reach_service_name(id: &SandboxId) -> String {
    format!("{}-reach", id.0)
}

#[must_use]
pub fn private_service_name(id: &SandboxId) -> String {
    format!("{}-private", id.0)
}

/// What a pod template takes from its sandbox's spec. The rest comes from the engine as it is
/// when the template is made.
pub struct Workload {
    labels: BTreeMap<String, String>,
    annotations: BTreeMap<String, String>,
    image: String,
    resources: ResourceRequirements,
    connector: bool,
}

impl Workload {
    #[must_use]
    pub fn new(id: &SandboxId, spec: &SandboxSpec) -> Self {
        Self {
            labels: labels::of(id, spec),
            annotations: labels::annotations(spec),
            image: spec.image.clone(),
            resources: resources(&spec.resources),
            connector: spec.connector,
        }
    }

    /// The workload `sandbox`'s pod template was made for, read back from it.
    pub fn recorded(sandbox: &Sandbox) -> Result<Self> {
        let unreadable = |what: &str| {
            Error::internal(
                format!("Sandbox {}", sandbox.metadata.name.as_deref().unwrap_or("")),
                format!("has no {what} in its pod template"),
            )
        };
        let template = &sandbox.spec.pod_template;
        let containers = || template.spec.iter().flat_map(|pod| &pod.containers);
        let container = containers()
            .find(|container| container.name == CONTAINER)
            .ok_or_else(|| unreadable(&format!("container {CONTAINER}")))?;
        Ok(Self {
            labels: template
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.labels.clone())
                .ok_or_else(|| unreadable("labels"))?,
            annotations: template
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.annotations.clone())
                .unwrap_or_default(),
            image: container.image.clone().ok_or_else(|| unreadable("image"))?,
            resources: container
                .resources
                .clone()
                .ok_or_else(|| unreadable("resources"))?,
            connector: containers().any(|container| container.name == CONNECTOR),
        })
    }
}

#[must_use]
pub fn build(id: &SandboxId, spec: &SandboxSpec, cfg: &AgentSandboxConfig) -> Sandbox {
    let workload = Workload::new(id, spec);
    Sandbox {
        metadata: ObjectMeta {
            name: Some(id.0.clone()),
            namespace: Some(cfg.namespace.clone()),
            labels: Some(workload.labels.clone()),
            annotations: Some(workload.annotations.clone()),
            ..ObjectMeta::default()
        },
        spec: crd::SandboxSpec {
            operating_mode: OperatingMode::Suspended,
            failed_pod_policy: Some(FailedPodPolicy::Recreate),
            pod_template: pod_template(id, &workload, cfg),
            volume_claim_templates: vec![home_claim(&spec.resources, cfg, &workload)],
        },
        status: None,
    }
}

#[must_use]
pub fn pod_template(
    id: &SandboxId,
    workload: &Workload,
    cfg: &AgentSandboxConfig,
) -> PodTemplateSpec {
    PodTemplateSpec {
        metadata: Some(ObjectMeta {
            labels: Some(workload.labels.clone()),
            annotations: Some(workload.annotations.clone()),
            ..ObjectMeta::default()
        }),
        spec: Some(pod_spec(id, workload, cfg)),
    }
}

/// The variables of the sandbox's sessions, as the sshd config `corral-sshd` reads.
#[must_use]
pub fn env_secret(
    id: &SandboxId,
    env: &VariableMap,
    namespace: &str,
    workload: &Workload,
) -> Secret {
    let config = session_env::sshd_config(env).into_bytes();
    let data = BTreeMap::from([(session_env::FILE.to_owned(), ByteString(config))]);
    secret(secret_name(id), namespace, workload, data)
}

/// The home files as `corral-init` reads them, staged by key, with the sandbox file again under a
/// key of its own for a connector; refused beyond what a Secret holds.
pub fn home_secret(
    id: &SandboxId,
    files: &HomeFiles,
    namespace: &str,
    workload: &Workload,
) -> Result<Secret> {
    let own = files
        .iter()
        .find(|(path, _)| path.as_str() == SANDBOX_FILE)
        .filter(|_| workload.connector);
    let Staged { manifest, files } = home_staging::stage(files);
    let mut data = BTreeMap::from([(
        home_staging::MANIFEST.to_owned(),
        ByteString(manifest.into_bytes()),
    )]);
    for (key, file) in files {
        data.insert(key, ByteString(file.content.expose_secret().to_vec()));
    }
    if let Some((_, own)) = own {
        data.insert(
            CONNECTOR_KEY.to_owned(),
            ByteString(own.content.expose_secret().to_vec()),
        );
    }
    let size: usize = data
        .iter()
        .map(|(key, value)| key.len() + value.0.len())
        .sum();
    if size > SECRET_LIMIT {
        return Err(Error::Invalid(format!(
            "the home files of sandbox {} take {size} bytes, more than the {SECRET_LIMIT} a \
             Kubernetes Secret holds",
            id.0
        )));
    }
    Ok(secret(home_secret_name(id), namespace, workload, data))
}

fn secret(
    name: String,
    namespace: &str,
    workload: &Workload,
    data: BTreeMap<String, ByteString>,
) -> Secret {
    Secret {
        metadata: ObjectMeta {
            name: Some(name),
            namespace: Some(namespace.to_owned()),
            labels: Some(workload.labels.clone()),
            annotations: Some(workload.annotations.clone()),
            ..ObjectMeta::default()
        },
        type_: Some("Opaque".to_owned()),
        data: Some(data),
        ..Secret::default()
    }
}

/// The Service of type `LoadBalancer` that gives the sandbox its reach, owned by its Sandbox
/// `owner` so that it goes with it. None without reach.
#[must_use]
pub fn reach_service(
    id: &SandboxId,
    reach: Option<&ReachRequest>,
    cfg: &ReachConfig,
    workload: &Workload,
    owner: &Sandbox,
) -> Option<Service> {
    let reach = reach?;
    let mut annotations = cfg.annotations.clone();
    if let Some(pool) = &cfg.address_pool {
        annotations.insert(ADDRESS_POOL.to_owned(), pool.clone());
    }
    annotations.extend(workload.annotations.clone());
    Some(Service {
        metadata: ObjectMeta {
            name: Some(reach_service_name(id)),
            namespace: owner.metadata.namespace.clone(),
            labels: Some(workload.labels.clone()),
            annotations: Some(annotations),
            owner_references: owner.owner_ref(&()).map(|owner| vec![owner]),
            ..ObjectMeta::default()
        },
        spec: Some(ServiceSpec {
            type_: Some("LoadBalancer".to_owned()),
            allocate_load_balancer_node_ports: Some(false),
            external_traffic_policy: Some("Local".to_owned()),
            load_balancer_class: cfg.load_balancer_class.clone(),
            selector: Some(selector(id)),
            ports: Some(reach.ports().iter().copied().map(service_port).collect()),
            ..ServiceSpec::default()
        }),
        status: None,
    })
}

/// The `ClusterIP` Service whose address is the sandbox's private address, owned by its Sandbox
/// `owner` so that it goes with it. It forwards only the ports it declares, so it declares each
/// of `ports`.
#[must_use]
pub fn private_service(
    id: &SandboxId,
    ports: &[Port],
    workload: &Workload,
    owner: &Sandbox,
) -> Service {
    Service {
        metadata: ObjectMeta {
            name: Some(private_service_name(id)),
            namespace: owner.metadata.namespace.clone(),
            labels: Some(workload.labels.clone()),
            annotations: Some(workload.annotations.clone()),
            owner_references: owner.owner_ref(&()).map(|owner| vec![owner]),
            ..ObjectMeta::default()
        },
        spec: Some(ServiceSpec {
            type_: Some("ClusterIP".to_owned()),
            ip_families: Some(vec!["IPv4".to_owned()]),
            selector: Some(selector(id)),
            ports: Some(ports.iter().copied().map(service_port).collect()),
            ..ServiceSpec::default()
        }),
        status: None,
    }
}

/// The address the cluster gave a sandbox's private Service.
pub fn private_address(service: &Service) -> Result<Ipv4Addr> {
    service
        .spec
        .as_ref()
        .and_then(|spec| spec.cluster_ip.as_deref()?.parse().ok())
        .ok_or_else(|| {
            Error::internal(
                format!("Service {}", service.metadata.name.as_deref().unwrap_or("")),
                "has no IPv4 cluster address",
            )
        })
}

fn selector(id: &SandboxId) -> BTreeMap<String, String> {
    BTreeMap::from([(labels::SANDBOX_ID.to_owned(), id.0.clone())])
}

fn service_port(port: Port) -> ServicePort {
    ServicePort {
        name: Some(format!("p{}-{}", port.number(), port.protocol())),
        port: i32::from(port.number()),
        protocol: Some(port.protocol().to_string().to_ascii_uppercase()),
        ..ServicePort::default()
    }
}

/// The reach a sandbox's Service gives it: its ports, and its address once the load balancer
/// assigned one.
#[must_use]
pub fn reached(service: &Service) -> Reached {
    let ports = service
        .spec
        .iter()
        .flat_map(|spec| spec.ports.iter().flatten())
        .filter_map(|port| {
            let protocol = port.protocol.as_deref().unwrap_or("TCP");
            Port::parse(&format!("{}/{}", port.port, protocol.to_ascii_lowercase())).ok()
        })
        .collect();
    let address = service.status.as_ref().and_then(|status| {
        let ingress = status.load_balancer.as_ref()?.ingress.as_ref()?.first()?;
        ingress.ip.as_deref()?.parse().ok()
    });
    Reached { address, ports }
}

/// The image's own entrypoint never runs. A root init container, running only the overlay's
/// static code as root, writes the sandbox user's account files and prepares the home as that
/// user, which at the first start clones the sandbox's repository with the image's own git; the
/// sandbox container runs as that user, with the account files mounted over the image's.
fn pod_spec(id: &SandboxId, workload: &Workload, cfg: &AgentSandboxConfig) -> PodSpec {
    PodSpec {
        service_account_name: Some(cfg.service_account.clone()),
        automount_service_account_token: Some(false),
        security_context: Some(PodSecurityContext {
            run_as_user: Some(SANDBOX_UID),
            run_as_group: Some(SANDBOX_UID),
            fs_group: Some(SANDBOX_UID),
            // Without it, the runtime also gives uid 1000 the groups the image's /etc/group
            // lists for its own user of that uid.
            supplemental_groups_policy: Some("Strict".to_owned()),
            ..PodSecurityContext::default()
        }),
        image_pull_secrets: (!cfg.image_pull_secrets.is_empty()).then(|| {
            cfg.image_pull_secrets
                .iter()
                .map(|name| LocalObjectReference { name: name.clone() })
                .collect()
        }),
        init_containers: Some(vec![init_container(workload)]),
        containers: [
            Some(sandbox_container(workload)),
            workload.connector.then(|| connector_container(cfg)),
        ]
        .into_iter()
        .flatten()
        .collect(),
        volumes: Some(vec![
            image_volume(OVERLAY_VOLUME, &cfg.overlay_image),
            Volume {
                name: ACCOUNTS_VOLUME.to_owned(),
                empty_dir: Some(EmptyDirVolumeSource::default()),
                ..Volume::default()
            },
            Volume {
                name: HOME_FILES_VOLUME.to_owned(),
                secret: Some(SecretVolumeSource {
                    secret_name: Some(home_secret_name(id)),
                    // The pod's fsGroup owns the files, and only the sandbox user is in it.
                    default_mode: Some(0o440),
                    ..SecretVolumeSource::default()
                }),
                ..Volume::default()
            },
            Volume {
                name: SESSION_ENV_VOLUME.to_owned(),
                secret: Some(SecretVolumeSource {
                    secret_name: Some(secret_name(id)),
                    default_mode: Some(0o440),
                    ..SecretVolumeSource::default()
                }),
                ..Volume::default()
            },
        ]),
        ..PodSpec::default()
    }
}

fn init_container(workload: &Workload) -> Container {
    Container {
        name: "corral-init".to_owned(),
        image: Some(workload.image.clone()),
        command: Some(argv(&[CORRAL_INIT, "prepare", ACCOUNTS_PATH])),
        security_context: Some(SecurityContext {
            run_as_user: Some(ROOT),
            run_as_group: Some(ROOT),
            ..SecurityContext::default()
        }),
        volume_mounts: Some(vec![
            home_mount(),
            read_only(HOME_FILES_VOLUME, home_staging::DIR),
            session_env_mount(),
            read_only(OVERLAY_VOLUME, OVERLAY_PATH),
            VolumeMount {
                name: ACCOUNTS_VOLUME.to_owned(),
                mount_path: ACCOUNTS_PATH.to_owned(),
                ..VolumeMount::default()
            },
        ]),
        ..Container::default()
    }
}

fn sandbox_container(workload: &Workload) -> Container {
    let mut mounts = vec![home_mount(), read_only(OVERLAY_VOLUME, OVERLAY_PATH)];
    mounts.extend(ACCOUNT_FILES.map(|(file, path)| VolumeMount {
        sub_path: Some(file.to_owned()),
        ..read_only(ACCOUNTS_VOLUME, path)
    }));
    mounts.push(session_env_mount());
    let env = [
        ("HOME", HOME_PATH),
        ("USER", "sandbox"),
        ("LOGNAME", "sandbox"),
        ("PATH", PATH),
    ];
    Container {
        name: CONTAINER.to_owned(),
        image: Some(workload.image.clone()),
        command: Some(argv(&[TINI, "--", CORRAL_INIT, "idle"])),
        working_dir: Some(HOME_PATH.to_owned()),
        env: Some(
            env.map(|(name, value)| EnvVar {
                name: name.to_owned(),
                value: Some(value.to_owned()),
                ..EnvVar::default()
            })
            .to_vec(),
        ),
        resources: Some(workload.resources.clone()),
        security_context: Some(SecurityContext {
            allow_privilege_escalation: Some(true),
            ..SecurityContext::default()
        }),
        volume_mounts: Some(mounts),
        ..Container::default()
    }
}

/// The overlay image's `corral connector`, in the pod beside the sandbox container and outside its
/// size, without any capability, with the sandbox's own token file.
fn connector_container(cfg: &AgentSandboxConfig) -> Container {
    Container {
        name: CONNECTOR.to_owned(),
        image: Some(cfg.overlay_image.clone()),
        // As the overlay's image volume pulls, so that a `latest` tag gives both the same image.
        image_pull_policy: Some("IfNotPresent".to_owned()),
        command: Some(argv(&CONNECTOR_COMMAND)),
        resources: Some(cfg.connector_resources.clone()),
        security_context: Some(SecurityContext {
            run_as_user: Some(ROOT),
            run_as_group: Some(ROOT),
            capabilities: Some(Capabilities {
                drop: Some(vec!["ALL".to_owned()]),
                ..Capabilities::default()
            }),
            ..SecurityContext::default()
        }),
        volume_mounts: Some(vec![VolumeMount {
            sub_path: Some(CONNECTOR_KEY.to_owned()),
            ..read_only(HOME_FILES_VOLUME, CONNECTOR_FILE)
        }]),
        ..Container::default()
    }
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

fn home_mount() -> VolumeMount {
    VolumeMount {
        name: HOME_VOLUME.to_owned(),
        mount_path: HOME_PATH.to_owned(),
        ..VolumeMount::default()
    }
}

fn session_env_mount() -> VolumeMount {
    VolumeMount {
        sub_path: Some(session_env::FILE.to_owned()),
        ..read_only(SESSION_ENV_VOLUME, session_env::PATH)
    }
}

fn read_only(volume: &str, path: &str) -> VolumeMount {
    VolumeMount {
        name: volume.to_owned(),
        mount_path: path.to_owned(),
        read_only: Some(true),
        ..VolumeMount::default()
    }
}

fn image_volume(name: &str, reference: &str) -> Volume {
    Volume {
        name: name.to_owned(),
        image: Some(ImageVolumeSource {
            reference: Some(reference.to_owned()),
            pull_policy: Some("IfNotPresent".to_owned()),
        }),
        ..Volume::default()
    }
}

fn resources(resources: &Resources) -> ResourceRequirements {
    let quantities = |pick: fn(Allocation) -> u64| {
        BTreeMap::from([
            (
                "cpu".to_owned(),
                Quantity(format!("{}m", pick(resources.cpu_millis))),
            ),
            (
                "memory".to_owned(),
                Quantity(pick(resources.memory_bytes).to_string()),
            ),
        ])
    };
    ResourceRequirements {
        requests: Some(quantities(Allocation::request)),
        limits: Some(quantities(Allocation::limit)),
        ..ResourceRequirements::default()
    }
}

fn home_claim(
    resources: &Resources,
    cfg: &AgentSandboxConfig,
    workload: &Workload,
) -> PersistentVolumeClaimTemplate {
    PersistentVolumeClaimTemplate {
        metadata: Some(ObjectMeta {
            name: Some(HOME_VOLUME.to_owned()),
            labels: Some(workload.labels.clone()),
            annotations: Some(workload.annotations.clone()),
            ..ObjectMeta::default()
        }),
        spec: PersistentVolumeClaimSpec {
            access_modes: Some(vec!["ReadWriteOnce".to_owned()]),
            storage_class_name: cfg.storage_class.clone(),
            resources: Some(VolumeResourceRequirements {
                requests: Some(BTreeMap::from([(
                    "storage".to_owned(),
                    Quantity(resources.home_bytes.to_string()),
                )])),
                ..VolumeResourceRequirements::default()
            }),
            ..PersistentVolumeClaimSpec::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::num::NonZeroU64;

    use corral_core::Error;
    use corral_core::domain::{
        Allocation, FileMode, Handle, HomeFile, HomeFiles, HomePath, Port, ReachRequest, Reached,
        Resources, SandboxId, SandboxName, UserId, VariableName,
    };
    use corral_core::ports::{SandboxSpec, VariableMap};
    use k8s_openapi::api::core::v1::Service;
    use secrecy::{SecretSlice, SecretString};
    use serde_json::{Value, json};

    use super::{
        Workload, build, env_secret, home_secret, pod_template, private_address, private_service,
        reach_service, reached,
    };
    use crate::{AgentSandboxConfig, ReachConfig};

    fn spec() -> SandboxSpec {
        SandboxSpec {
            owner: Handle::parse("adam").unwrap(),
            user: UserId(uuid::Uuid::nil()),
            name: SandboxName::parse("main").unwrap(),
            image: "ghcr.io/adamaq01/corral-sandbox:1".to_owned(),
            resources: Resources {
                cpu_millis: Allocation::new(500, 2000).unwrap(),
                memory_bytes: Allocation::new(1 << 30, 4 << 30).unwrap(),
                home_bytes: NonZeroU64::new(10 << 30).unwrap(),
            },
            reach: None,
            connector: false,
        }
    }

    fn env() -> VariableMap {
        [
            ("ANTHROPIC_API_KEY", "sk-ant-1"),
            ("GH_TOKEN", "gh#\"quoted\\"),
        ]
        .into_iter()
        .map(|(name, value)| {
            (
                VariableName::parse(name).unwrap(),
                SecretString::from(value),
            )
        })
        .collect()
    }

    fn cfg() -> AgentSandboxConfig {
        AgentSandboxConfig {
            namespace: "corral-sandboxes".to_owned(),
            service_account: "corral-sandbox".to_owned(),
            storage_class: Some("tns-csi-nvmeof".to_owned()),
            overlay_image: "ghcr.io/adamaq01/corral-overlay:sha-1".to_owned(),
            image_pull_secrets: Vec::new(),
            reach: ReachConfig::default(),
            connector_resources: crate::config::connector_resources(),
        }
    }

    fn labels() -> Value {
        json!({
            "app.kubernetes.io/managed-by": "corral",
            "corral.adamaq01.fr/owner": "adam",
            "corral.adamaq01.fr/sandbox": "main",
            "corral.adamaq01.fr/sandbox-id": "sbx-0123456789ab",
            "corral.adamaq01.fr/user-id": "00000000-0000-0000-0000-000000000000",
        })
    }

    fn annotations() -> Value {
        json!({
            "corral.adamaq01.fr/owner": "adam",
            "corral.adamaq01.fr/sandbox": "main",
            "corral.adamaq01.fr/user-id": "00000000-0000-0000-0000-000000000000",
        })
    }

    fn manifests() -> (Value, Value) {
        let id = SandboxId("sbx-0123456789ab".to_owned());
        let spec = spec();
        let cfg = cfg();
        (
            serde_json::to_value(build(&id, &spec, &cfg)).unwrap(),
            serde_json::to_value(env_secret(
                &id,
                &env(),
                &cfg.namespace,
                &Workload::new(&id, &spec),
            ))
            .unwrap(),
        )
    }

    #[test]
    fn manifest_sets_identity_security_and_volumes() {
        let (sandbox, _) = manifests();
        let (labels, annotations) = (labels(), annotations());
        assert_eq!(sandbox["apiVersion"], "agents.x-k8s.io/v1beta1");
        assert_eq!(sandbox["kind"], "Sandbox");
        assert_eq!(sandbox["metadata"]["name"], "sbx-0123456789ab");
        assert_eq!(sandbox["metadata"]["namespace"], "corral-sandboxes");
        assert_eq!(sandbox["metadata"]["labels"], labels);
        assert_eq!(sandbox["metadata"]["annotations"], annotations);
        assert_eq!(sandbox["spec"]["operatingMode"], "Suspended");
        assert_eq!(sandbox["spec"]["failedPodPolicy"], "Recreate");
        assert!(sandbox["spec"].get("shutdownTime").is_none());

        let template = &sandbox["spec"]["podTemplate"];
        assert_eq!(template["metadata"]["labels"], labels);
        assert_eq!(template["metadata"]["annotations"], annotations);
        let pod = &template["spec"];
        assert_eq!(pod["serviceAccountName"], "corral-sandbox");
        assert_eq!(pod["automountServiceAccountToken"], false);
        assert_eq!(
            pod["securityContext"],
            json!({
                "runAsUser": 1000,
                "runAsGroup": 1000,
                "fsGroup": 1000,
                "supplementalGroupsPolicy": "Strict",
            })
        );
        let home = json!({"name": "home", "mountPath": "/home/sandbox"});
        let overlay =
            json!({"name": "corral-overlay", "mountPath": "/opt/corral", "readOnly": true});
        let account = |file: &str, path: &str| json!({"name": "corral-accounts", "mountPath": path, "readOnly": true, "subPath": file});
        assert_eq!(
            pod["initContainers"],
            json!([{
                "name": "corral-init",
                "image": "ghcr.io/adamaq01/corral-sandbox:1",
                "command": ["/opt/corral/bin/corral-init", "prepare", "/run/corral-accounts"],
                "securityContext": {"runAsUser": 0, "runAsGroup": 0},
                "volumeMounts": [
                    home,
                    {"name": "home-files", "mountPath": "/etc/corral/home-files", "readOnly": true},
                    {"name": "session-env", "mountPath": "/etc/corral/sshd_env.conf", "readOnly": true, "subPath": "sshd_env.conf"},
                    overlay,
                    {"name": "corral-accounts", "mountPath": "/run/corral-accounts"},
                ],
            }])
        );
        assert_eq!(
            pod["containers"],
            json!([{
                "name": "sandbox",
                "image": "ghcr.io/adamaq01/corral-sandbox:1",
                "command": ["/opt/corral/bin/tini", "--", "/opt/corral/bin/corral-init", "idle"],
                "workingDir": "/home/sandbox",
                "env": [
                    {"name": "HOME", "value": "/home/sandbox"},
                    {"name": "USER", "value": "sandbox"},
                    {"name": "LOGNAME", "value": "sandbox"},
                    {"name": "PATH", "value": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/opt/corral/bin:/opt/corral/fallback"},
                ],
                "resources": {
                    "requests": {"cpu": "500m", "memory": "1073741824"},
                    "limits": {"cpu": "2000m", "memory": "4294967296"},
                },
                "securityContext": {"allowPrivilegeEscalation": true},
                "volumeMounts": [
                    home,
                    overlay,
                    account("passwd", "/etc/passwd"),
                    account("group", "/etc/group"),
                    account("shadow", "/etc/shadow"),
                    account("sudoers", "/etc/sudoers.d/corral-sandbox"),
                    account("profile.sh", "/etc/profile.d/corral.sh"),
                    {"name": "session-env", "mountPath": "/etc/corral/sshd_env.conf", "readOnly": true, "subPath": "sshd_env.conf"},
                ],
            }])
        );
    }

    #[test]
    fn manifest_mounts_the_overlay_and_the_session_variables_and_claims_the_home() {
        let (sandbox, _) = manifests();
        let pod = &sandbox["spec"]["podTemplate"]["spec"];
        let (labels, annotations) = (&sandbox["metadata"]["labels"], annotations());
        assert_eq!(
            pod["volumes"],
            json!([
                {
                    "name": "corral-overlay",
                    "image": {"reference": "ghcr.io/adamaq01/corral-overlay:sha-1", "pullPolicy": "IfNotPresent"},
                },
                {"name": "corral-accounts", "emptyDir": {}},
                {
                    "name": "home-files",
                    "secret": {"secretName": "sbx-0123456789ab-home", "defaultMode": 0o440},
                },
                {
                    "name": "session-env",
                    "secret": {"secretName": "sbx-0123456789ab-env", "defaultMode": 0o440},
                },
            ])
        );
        assert_eq!(
            sandbox["spec"]["volumeClaimTemplates"],
            json!([{
                "metadata": {"name": "home", "labels": labels, "annotations": annotations},
                "spec": {
                    "accessModes": ["ReadWriteOnce"],
                    "storageClassName": "tns-csi-nvmeof",
                    "resources": {"requests": {"storage": "10737418240"}},
                },
            }])
        );
    }

    #[test]
    fn a_sandbox_reads_back_as_the_workload_its_pod_template_was_made_for() {
        let id = SandboxId("sbx-0123456789ab".to_owned());
        let sandbox = build(&id, &spec(), &cfg());

        let recorded = Workload::recorded(&sandbox).unwrap();
        assert_eq!(
            serde_json::to_value(pod_template(&id, &recorded, &cfg())).unwrap(),
            serde_json::to_value(&sandbox.spec.pod_template).unwrap()
        );

        let mut bare = sandbox;
        bare.spec
            .pod_template
            .spec
            .as_mut()
            .unwrap()
            .containers
            .clear();
        assert!(matches!(
            Workload::recorded(&bare),
            Err(Error::Internal { .. })
        ));
    }

    fn connected() -> SandboxSpec {
        SandboxSpec {
            connector: true,
            ..spec()
        }
    }

    #[test]
    fn a_sandbox_whose_spec_has_a_connector_gets_one_beside_it_outside_its_size() {
        let id = SandboxId("sbx-0123456789ab".to_owned());
        let (plain, _) = manifests();
        let sandbox = serde_json::to_value(build(&id, &connected(), &cfg())).unwrap();
        let pod = &sandbox["spec"]["podTemplate"]["spec"];
        let plain_pod = &plain["spec"]["podTemplate"]["spec"];
        assert_eq!(pod["containers"][0], plain_pod["containers"][0]);
        assert_eq!(pod["initContainers"], plain_pod["initContainers"]);
        assert_eq!(pod["volumes"], plain_pod["volumes"]);
        assert_eq!(
            pod["containers"][1],
            json!({
                "name": "connector",
                "image": "ghcr.io/adamaq01/corral-overlay:sha-1",
                "imagePullPolicy": "IfNotPresent",
                "command": ["/bin/tini", "--", "/bin/corral", "connector"],
                "resources": {
                    "requests": {"cpu": "50m", "memory": "64Mi"},
                    "limits": {"memory": "256Mi"},
                },
                "securityContext": {
                    "runAsUser": 0,
                    "runAsGroup": 0,
                    "capabilities": {"drop": ["ALL"]},
                },
                "volumeMounts": [{
                    "name": "home-files",
                    "mountPath": "/etc/corral/sandbox.json",
                    "readOnly": true,
                    "subPath": "sandbox.json",
                }],
            })
        );
        assert_eq!(pod["containers"].as_array().unwrap().len(), 2);

        let cfg = AgentSandboxConfig {
            connector_resources: serde_json::from_value(
                json!({"requests": {"cpu": "100m", "memory": "128Mi"}, "limits": {"memory": "1Gi"}}),
            )
            .unwrap(),
            ..cfg()
        };
        let sandbox = serde_json::to_value(build(&id, &connected(), &cfg)).unwrap();
        let containers = &sandbox["spec"]["podTemplate"]["spec"]["containers"];
        assert_eq!(
            containers[1]["resources"],
            json!({"requests": {"cpu": "100m", "memory": "128Mi"}, "limits": {"memory": "1Gi"}})
        );
        assert_eq!(
            containers[0]["resources"],
            json!({
                "requests": {"cpu": "500m", "memory": "1073741824"},
                "limits": {"cpu": "2000m", "memory": "4294967296"},
            }),
            "the sandbox keeps its own size"
        );
    }

    #[test]
    fn the_connector_reads_back_and_reads_the_sandbox_file_from_the_home_secret() {
        let id = SandboxId("sbx-0123456789ab".to_owned());
        let sandbox = build(&id, &connected(), &cfg());
        let recorded = Workload::recorded(&sandbox).unwrap();
        assert_eq!(
            serde_json::to_value(pod_template(&id, &recorded, &cfg())).unwrap(),
            serde_json::to_value(&sandbox.spec.pod_template).unwrap()
        );

        let own = HomeFile {
            mode: FileMode::new(0o600).unwrap(),
            content: SecretSlice::from(br#"{"token": "corral_sbx_1"}"#.to_vec()),
        };
        let mut files = home_files(&[2]);
        files.insert(HomePath::parse(".config/corral/sandbox.json").unwrap(), own);
        let data = |workload: &Workload| {
            let secret = home_secret(&id, &files, "corral-sandboxes", workload).unwrap();
            serde_json::to_value(secret).unwrap()["data"].clone()
        };
        let with_connector = data(&recorded);
        assert_eq!(
            with_connector["sandbox.json"], "eyJ0b2tlbiI6ICJjb3JyYWxfc2J4XzEifQ==",
            "{with_connector}"
        );
        let without = data(&Workload::new(&id, &spec()));
        assert!(without.get("sandbox.json").is_none(), "{without}");
        let mut staged = with_connector.as_object().unwrap().clone();
        staged.remove("sandbox.json");
        assert_eq!(Value::Object(staged), without);
    }

    #[test]
    fn without_a_storage_class_the_home_claim_uses_the_cluster_default() {
        let cfg = AgentSandboxConfig {
            storage_class: None,
            ..cfg()
        };
        let sandbox = serde_json::to_value(build(
            &SandboxId("sbx-0123456789ab".to_owned()),
            &spec(),
            &cfg,
        ))
        .unwrap();
        let claim = &sandbox["spec"]["volumeClaimTemplates"][0]["spec"];
        assert_eq!(claim["resources"]["requests"]["storage"], "10737418240");
        assert!(claim.get("storageClassName").is_none(), "{claim}");
    }

    #[test]
    fn pods_pull_with_the_secrets_the_engine_names() {
        let id = SandboxId("sbx-0123456789ab".to_owned());
        let pull_secret = |cfg: &AgentSandboxConfig| {
            serde_json::to_value(build(&id, &spec(), cfg)).unwrap()["spec"]["podTemplate"]["spec"]
                .get("imagePullSecrets")
                .cloned()
        };
        assert_eq!(pull_secret(&cfg()), None);
        let cfg = AgentSandboxConfig {
            image_pull_secrets: vec!["registry-lan".to_owned(), "ghcr".to_owned()],
            ..cfg()
        };
        assert_eq!(
            pull_secret(&cfg),
            Some(json!([{"name": "registry-lan"}, {"name": "ghcr"}]))
        );
    }

    #[test]
    fn the_env_secret_holds_the_sshd_config_of_the_session_variables() {
        let (_, secret) = manifests();
        assert_eq!(
            secret,
            json!({
                "apiVersion": "v1",
                "kind": "Secret",
                "metadata": {
                    "name": "sbx-0123456789ab-env",
                    "namespace": "corral-sandboxes",
                    "labels": labels(),
                    "annotations": annotations(),
                },
                "type": "Opaque",
                "data": {"sshd_env.conf": "U2V0RW52ICJBTlRIUk9QSUNfQVBJX0tFWT1zay1hbnQtMSIgIkdIX1RPS0VOPWdoI1wicXVvdGVkXFwiCg=="},
            })
        );
    }

    fn home_files(sizes: &[usize]) -> HomeFiles {
        sizes
            .iter()
            .enumerate()
            .map(|(index, size)| {
                (
                    HomePath::parse(&format!("dir/file-{index}")).unwrap(),
                    HomeFile {
                        mode: FileMode::new(0o640).unwrap(),
                        content: SecretSlice::from(vec![b'x'; *size]),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn the_home_secret_stages_files_by_key_up_to_a_secrets_size() {
        let id = SandboxId("sbx-0123456789ab".to_owned());
        let workload = Workload::new(&id, &spec());
        let secret = home_secret(&id, &home_files(&[2, 3]), "corral-sandboxes", &workload).unwrap();
        assert_eq!(
            serde_json::to_value(secret).unwrap(),
            json!({
                "apiVersion": "v1",
                "kind": "Secret",
                "metadata": {
                    "name": "sbx-0123456789ab-home",
                    "namespace": "corral-sandboxes",
                    "labels": labels(),
                    "annotations": annotations(),
                },
                "type": "Opaque",
                "data": {
                    "manifest": "MCAwNjQwIGRpci9maWxlLTAKMSAwNjQwIGRpci9maWxlLTEK",
                    "0": "eHg=",
                    "1": "eHh4",
                },
            })
        );

        let manifest = "0 0640 dir/file-0\n1 0640 dir/file-1\n".len() + "manifest".len() + 2;
        let fits = (1 << 20) - manifest - (1 << 19);
        home_secret(&id, &home_files(&[1 << 19, fits]), "ns", &workload).unwrap();
        assert!(matches!(
            home_secret(&id, &home_files(&[1 << 19, fits + 1]), "ns", &workload),
            Err(Error::Invalid(_))
        ));
    }

    const SANDBOX_UID: &str = "5f0c3a52-8b1e-4d6f-9a7e-2c4b1d0e9f37";

    fn port(text: &str) -> Port {
        Port::parse(text).unwrap()
    }

    fn reaching(ports: &[&str]) -> ReachRequest {
        ReachRequest::new(ports.iter().map(|text| port(text)).collect()).unwrap()
    }

    fn reach_of(reach: Option<&ReachRequest>, settings: &ReachConfig) -> Option<Service> {
        let id = SandboxId("sbx-0123456789ab".to_owned());
        let mut sandbox = build(&id, &spec(), &cfg());
        sandbox.metadata.uid = Some(SANDBOX_UID.to_owned());
        reach_service(&id, reach, settings, &Workload::new(&id, &spec()), &sandbox)
    }

    #[test]
    fn a_reach_is_a_load_balancer_service_in_the_pool_that_goes_with_its_sandbox() {
        let cfg = ReachConfig {
            address_pool: Some("default".to_owned()),
            load_balancer_class: Some("metallb.io/metallb".to_owned()),
            annotations: BTreeMap::from([("lan.example/team".to_owned(), "home".to_owned())]),
        };
        let service = reach_of(Some(&reaching(&["8080/tcp", "53/udp"])), &cfg).unwrap();
        let service = serde_json::to_value(service).unwrap();

        let mut annotations = annotations();
        annotations["metallb.io/address-pool"] = json!("default");
        annotations["lan.example/team"] = json!("home");
        assert_eq!(
            service,
            json!({
                "apiVersion": "v1",
                "kind": "Service",
                "metadata": {
                    "name": "sbx-0123456789ab-reach",
                    "namespace": "corral-sandboxes",
                    "labels": labels(),
                    "annotations": annotations,
                    "ownerReferences": [{
                        "apiVersion": "agents.x-k8s.io/v1beta1",
                        "kind": "Sandbox",
                        "name": "sbx-0123456789ab",
                        "uid": SANDBOX_UID,
                    }],
                },
                "spec": {
                    "type": "LoadBalancer",
                    "allocateLoadBalancerNodePorts": false,
                    "externalTrafficPolicy": "Local",
                    "loadBalancerClass": "metallb.io/metallb",
                    "selector": {"corral.adamaq01.fr/sandbox-id": "sbx-0123456789ab"},
                    "ports": [
                        {"name": "p8080-tcp", "port": 8080, "protocol": "TCP"},
                        {"name": "p53-udp", "port": 53, "protocol": "UDP"},
                    ],
                },
            })
        );

        let (sandbox, _) = manifests();
        let pod = &sandbox["spec"]["podTemplate"]["metadata"]["labels"];
        let selector = service["spec"]["selector"].as_object().unwrap();
        assert!(!selector.is_empty());
        for (key, value) in selector {
            assert_eq!(&pod[key], value, "the sandbox's pod has {key}");
        }
    }

    #[test]
    fn without_a_pool_or_a_class_the_load_balancer_picks_them_and_without_reach_there_is_no_service()
     {
        let service = reach_of(Some(&reaching(&["8080/tcp"])), &ReachConfig::default()).unwrap();
        let service = serde_json::to_value(service).unwrap();
        assert_eq!(service["metadata"]["annotations"], annotations());
        assert!(
            service["spec"].get("loadBalancerClass").is_none(),
            "{service}"
        );

        let cfg = ReachConfig {
            address_pool: Some("default".to_owned()),
            ..ReachConfig::default()
        };
        assert!(reach_of(None, &cfg).is_none());
    }

    #[test]
    fn a_reach_service_reads_back_as_its_ports_and_its_address_once_assigned() {
        let made = reach_of(
            Some(&reaching(&["8080/tcp", "8080/udp"])),
            &ReachConfig::default(),
        )
        .unwrap();
        let as_served = |status: Value| {
            let mut service = serde_json::to_value(&made).unwrap();
            service["status"] = status;
            serde_json::from_value::<Service>(service).unwrap()
        };
        let ports = vec![port("8080/tcp"), port("8080/udp")];

        for unassigned in [json!(null), json!({"loadBalancer": {}})] {
            assert_eq!(
                reached(&as_served(unassigned)),
                Reached {
                    address: None,
                    ports: ports.clone()
                }
            );
        }
        let assigned =
            json!({"loadBalancer": {"ingress": [{"ip": "192.168.2.241", "ipMode": "VIP"}]}});
        assert_eq!(
            reached(&as_served(assigned)),
            Reached {
                address: Some("192.168.2.241".parse().unwrap()),
                ports,
            }
        );
    }

    fn private_of(ports: &[&str]) -> Service {
        let id = SandboxId("sbx-0123456789ab".to_owned());
        let mut sandbox = build(&id, &spec(), &cfg());
        sandbox.metadata.uid = Some(SANDBOX_UID.to_owned());
        let ports: Vec<Port> = ports.iter().map(|text| port(text)).collect();
        private_service(&id, &ports, &Workload::new(&id, &spec()), &sandbox)
    }

    #[test]
    fn a_private_address_is_a_cluster_ip_with_each_private_port_that_goes_with_its_sandbox() {
        let service = serde_json::to_value(private_of(&["53/udp", "5432/tcp"])).unwrap();
        assert_eq!(
            service,
            json!({
                "apiVersion": "v1",
                "kind": "Service",
                "metadata": {
                    "name": "sbx-0123456789ab-private",
                    "namespace": "corral-sandboxes",
                    "labels": labels(),
                    "annotations": annotations(),
                    "ownerReferences": [{
                        "apiVersion": "agents.x-k8s.io/v1beta1",
                        "kind": "Sandbox",
                        "name": "sbx-0123456789ab",
                        "uid": SANDBOX_UID,
                    }],
                },
                "spec": {
                    "type": "ClusterIP",
                    "ipFamilies": ["IPv4"],
                    "selector": {"corral.adamaq01.fr/sandbox-id": "sbx-0123456789ab"},
                    "ports": [
                        {"name": "p53-udp", "port": 53, "protocol": "UDP"},
                        {"name": "p5432-tcp", "port": 5432, "protocol": "TCP"},
                    ],
                },
            })
        );
    }

    #[test]
    fn a_private_service_reads_back_as_its_cluster_address() {
        let as_served = |cluster_ip: Value| {
            let mut service = serde_json::to_value(private_of(&["5432/tcp"])).unwrap();
            service["spec"]["clusterIP"] = cluster_ip;
            serde_json::from_value::<Service>(service).unwrap()
        };
        assert_eq!(
            private_address(&as_served(json!("10.96.12.34"))).unwrap(),
            "10.96.12.34".parse::<std::net::Ipv4Addr>().unwrap()
        );
        for unassigned in [json!(null), json!("None"), json!("fd00::12")] {
            assert!(matches!(
                private_address(&as_served(unassigned)),
                Err(Error::Internal { .. })
            ));
        }
    }
}
