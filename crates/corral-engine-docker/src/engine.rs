use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bollard::models::{ContainerCreateBody, ContainerInspectResponse, NetworkCreateRequest};
use bollard::query_parameters::{
    CreateContainerOptionsBuilder, ListContainersOptionsBuilder, RemoveContainerOptionsBuilder,
    RemoveVolumeOptions, RenameContainerOptionsBuilder, UploadToContainerOptionsBuilder,
};
use bollard::{Docker, body_full};
use corral_core::domain::{Port, Reached, SandboxId, SandboxStatus};
use corral_core::ports::labels::{MANAGED_BY, MANAGER, SANDBOX_ID};
use corral_core::ports::{
    Boot, Inspection, Readiness, RegistryLogins, RunningLimit, SandboxEngine, SandboxSpec, Started,
};
use corral_core::{Error, Result};
use tokio::sync::{Mutex, MutexGuard};
use tracing::{debug, info, warn};

use crate::container;
use crate::docker_error::is_not_found;
use crate::docker_exec::DockerExec;
use crate::{DockerConfig, image, inspection, pinning, session_files, status};

const READY_POLL: Duration = Duration::from_millis(250);
/// `corral-init` marks the sandbox ready once its accounts and home are written.
const MARKED_READY: [&str; 4] = ["/opt/corral/bin/busybox", "test", "-e", "/run/corral/ready"];
// Image mounts, which bring the overlay into every sandbox, came with Docker Engine 28.
const IMAGE_MOUNTS: (u32, u32) = (1, 48);

pub struct DockerEngine {
    docker: Docker,
    config: DockerConfig,
    /// The image ID of the overlay, pinned when the engine connected.
    overlay: String,
    /// The credentials pulls use, for the registries that need them.
    logins: Arc<dyn RegistryLogins>,
    running: Arc<dyn RunningLimit>,
    /// Held by a start from its capacity check until its container started, and by a create from
    /// its check of the ports it publishes until its container holds them, so concurrent starts
    /// cannot pass the running limit together, nor two sandboxes take one port or one address.
    wakes: Mutex<()>,
}

impl DockerEngine {
    pub async fn connect(
        config: DockerConfig,
        running: Arc<dyn RunningLimit>,
        logins: Arc<dyn RegistryLogins>,
    ) -> Result<Self> {
        let docker = Docker::connect_with_defaults()
            .map_err(|err| Error::internal("connect to Docker", err))?;
        match docker.inspect_network(&config.network, None).await {
            Ok(_) => {}
            Err(err) if is_not_found(&err) => {
                let network = NetworkCreateRequest {
                    name: config.network.clone(),
                    labels: Some(HashMap::from([(MANAGED_BY.to_owned(), MANAGER.to_owned())])),
                    ..NetworkCreateRequest::default()
                };
                docker.create_network(network).await.map_err(|err| {
                    Error::internal(format!("create the Docker network {}", config.network), err)
                })?;
                info!(
                    network = config.network,
                    "created the network sandboxes join"
                );
            }
            Err(err) => return Err(Error::internal("reach the Docker daemon", err)),
        }
        let version = docker
            .version()
            .await
            .map_err(|err| Error::internal("read the Docker daemon's version", err))?;
        let api = version.api_version.unwrap_or_default();
        if api_version(&api).is_none_or(|api| api < IMAGE_MOUNTS) {
            return Err(Error::internal(
                "the Docker daemon",
                format!(
                    "speaks API {api}: Corral needs Docker Engine 28 or later (API 1.48), whose \
                     image mounts bring the Corral overlay into sandboxes"
                ),
            ));
        }
        let registries = logins.registries().await?;
        let overlay = image::refresh(&docker, &config.overlay_image, &registries).await?;
        Ok(Self {
            docker,
            config,
            overlay,
            logins,
            running,
            wakes: Mutex::default(),
        })
    }

    async fn running_ids(&self) -> Result<Vec<SandboxId>> {
        let filters = HashMap::from([
            ("label", vec![format!("{MANAGED_BY}={MANAGER}")]),
            ("network", vec![self.config.network.clone()]),
            ("status", vec!["running".to_owned()]),
        ]);
        let options = ListContainersOptionsBuilder::default()
            .filters(&filters)
            .build();
        let running = self
            .docker
            .list_containers(Some(options))
            .await
            .map_err(|err| Error::internal("list running sandboxes", err))?;
        Ok(running
            .iter()
            .filter_map(|container| container.labels.as_ref()?.get(SANDBOX_ID))
            .map(|id| SandboxId(id.clone()))
            .collect())
    }

    async fn inspect(&self, id: &SandboxId) -> Result<Option<ContainerInspectResponse>> {
        self.inspect_named(&container::name(id)).await
    }

    /// Refuses a port of the definition's reach that another sandbox's container publishes,
    /// asleep or not, since the host has each port once.
    async fn refuse_taken(&self, id: &SandboxId, definition: &container::Definition) -> Result<()> {
        let Some(reach) = &definition.reach else {
            return Ok(());
        };
        let filters = HashMap::from([("label", vec![format!("{MANAGED_BY}={MANAGER}")])]);
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&filters)
            .build();
        let containers = self
            .docker
            .list_containers(Some(options))
            .await
            .map_err(|err| Error::internal("list sandboxes", err))?;
        for summary in containers {
            let labels = summary.labels.unwrap_or_default();
            let Some(other) = summary.id.filter(|_| labels.get(SANDBOX_ID) != Some(&id.0)) else {
                continue;
            };
            let Some(other) = self.inspect_named(&other).await? else {
                continue;
            };
            let held = container::published(&other);
            if let Some(port) = reach.ports().iter().find(|port| held.contains(port)) {
                let holder = container::sandbox_named(&labels);
                return Err(Error::Conflict(format!(
                    "port {port} is taken by sandbox {holder}"
                )));
            }
        }
        Ok(())
    }

    /// The lowest address of the network free for a sandbox's container to be pinned to. Runs
    /// under `wakes`.
    async fn free_address(&self) -> Result<Ipv4Addr> {
        let network = &self.config.network;
        let inspected = self
            .docker
            .inspect_network(network, None)
            .await
            .map_err(|err| Error::internal(format!("inspect the Docker network {network}"), err))?;
        let filters = HashMap::from([("label", vec![format!("{MANAGED_BY}={MANAGER}")])]);
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&filters)
            .build();
        let containers = self
            .docker
            .list_containers(Some(options))
            .await
            .map_err(|err| Error::internal("list sandboxes", err))?;
        let pinned: Vec<Ipv4Addr> = containers
            .iter()
            .filter_map(|summary| container::pinned(summary.labels.as_ref()?))
            .collect();
        pinning::lowest_free(&inspected, &pinned)
    }

    async fn inspect_named(&self, name: &str) -> Result<Option<ContainerInspectResponse>> {
        match self.docker.inspect_container(name, None).await {
            Ok(found) => Ok(Some(found)),
            Err(err) if is_not_found(&err) => Ok(None),
            Err(err) => Err(Error::internal(format!("inspect {name}"), err)),
        }
    }

    /// Finishes a recreate that stopped after removing the old container: its replacement is
    /// complete, and only lacks the sandbox's name.
    async fn settled(&self, id: &SandboxId) -> Result<Option<ContainerInspectResponse>> {
        if let Some(found) = self.inspect(id).await? {
            return Ok(Some(found));
        }
        let replacement = container::replacement_name(id);
        if self.inspect_named(&replacement).await?.is_none() {
            return Ok(None);
        }
        self.rename(&replacement, &container::name(id)).await?;
        self.inspect(id).await
    }

    /// Recreates a stopped container that is not what `create` would make today from `spec`, or
    /// without one from what it was made from, keeping its home volume. The replacement is
    /// complete before the old container goes.
    async fn converge(
        &self,
        id: &SandboxId,
        spec: Option<&SandboxSpec>,
        current: ContainerInspectResponse,
    ) -> Result<ContainerInspectResponse> {
        let mut recorded = container::Definition::recorded(id, &current)?;
        let address = match recorded.address {
            Some(address) => address,
            None => self.free_address().await?,
        };
        recorded.address = Some(address);
        let definition = match spec {
            Some(spec) => container::Definition::new(id, spec, address)?,
            None => recorded,
        };
        self.refuse_taken(id, &definition).await?;
        let registries = self.logins.registries().await?;
        let image_id = image::ensure_present(&self.docker, &definition.image, &registries).await?;
        let body = container::body(id, &definition, &self.wiring());
        if container::is_made_from(&current, &body, &image_id) {
            return Ok(current);
        }
        let (name, replacement) = (container::name(id), container::replacement_name(id));
        self.remove(&replacement, true).await?;
        self.create_container(&replacement, body).await?;
        self.remove(&name, false).await?;
        self.rename(&replacement, &name).await?;
        debug!(sandbox = %id.0, image = definition.image, "remade a container");
        self.inspect(id).await?.ok_or_else(|| missing(id))
    }

    /// Makes the connector beside the sandbox's container `sandbox` as the engine would make it
    /// today when `spec` asks for one, or without a spec when the sandbox has one, and removes it
    /// otherwise. Says whether the sandbox has one.
    async fn converge_connector(
        &self,
        id: &SandboxId,
        spec: Option<&SandboxSpec>,
        sandbox: &ContainerInspectResponse,
    ) -> Result<bool> {
        let name = container::connector_name(id);
        let current = self.inspect_named(&name).await?;
        if !spec.map_or(current.is_some(), |spec| spec.connector) {
            if current.is_some() {
                self.remove(&name, true).await?;
                debug!(sandbox = %id.0, "removed a connector");
            }
            return Ok(false);
        }
        let body = container::connector_body(sandbox, &self.overlay, &self.config.connector)?;
        if current.is_some_and(|current| container::is_made_from(&current, &body, &self.overlay)) {
            return Ok(true);
        }
        self.remove(&name, true).await?;
        self.create_container(&name, body).await?;
        debug!(sandbox = %id.0, "made a connector");
        Ok(true)
    }

    async fn upload(&self, name: &str, archive: Vec<u8>, what: &str) -> Result<()> {
        let at_root = UploadToContainerOptionsBuilder::default().path("/").build();
        self.docker
            .upload_to_container(name, Some(at_root), body_full(archive.into()))
            .await
            .map_err(|err| Error::internal(format!("write {what} of {name}"), err))
    }

    fn wiring(&self) -> container::Wiring<'_> {
        container::Wiring {
            network: &self.config.network,
            overlay: &self.overlay,
            host_address: self.config.host_address,
        }
    }

    async fn create_container(&self, name: &str, body: ContainerCreateBody) -> Result<()> {
        let options = CreateContainerOptionsBuilder::default().name(name).build();
        self.docker
            .create_container(Some(options), body)
            .await
            .map(drop)
            .map_err(|err| Error::internal(format!("create {name}"), err))
    }

    /// Without `force`, refuses a running container.
    async fn remove(&self, name: &str, force: bool) -> Result<()> {
        let options = RemoveContainerOptionsBuilder::default()
            .force(force)
            .build();
        match self.docker.remove_container(name, Some(options)).await {
            Err(err) if !is_not_found(&err) => Err(Error::internal(format!("remove {name}"), err)),
            _ => Ok(()),
        }
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let options = RenameContainerOptionsBuilder::default().name(to).build();
        self.docker
            .rename_container(from, options)
            .await
            .map_err(|err| Error::internal(format!("rename {from} to {to}"), err))
    }

    // Runs under `wakes`, which holds other starts off until the container has started.
    async fn boot(
        &self,
        id: &SandboxId,
        spec: Option<&SandboxSpec>,
        current: ContainerInspectResponse,
        boot: &Boot,
    ) -> Result<ContainerInspectResponse> {
        let max = self.running.max_running().await?;
        if self.running_ids().await?.len() >= max {
            return Err(Error::LimitReached(format!(
                "{max} sandboxes are already running"
            )));
        }
        let current = self.converge(id, spec, current).await?;
        let connector = self.converge_connector(id, spec, &current).await?;
        let name = container::name(id);
        self.upload(&name, session_files::archive(boot), "the session files")
            .await?;
        self.docker
            .start_container(&name, None)
            .await
            .map_err(|err| Error::internal(format!("start {name}"), err))?;
        if connector {
            let connector = container::connector_name(id);
            let file = session_files::connector_archive(boot);
            self.upload(&connector, file, "the sandbox file").await?;
            // One that ran on after its sandbox stopped by itself is still in the network
            // namespace the sandbox had then, which only a restart leaves.
            self.docker
                .restart_container(&connector, None)
                .await
                .map_err(|err| Error::internal(format!("start {connector}"), err))?;
        }
        Ok(current)
    }

    async fn wait_until_ready(&self, id: &SandboxId, patience: Duration) -> Result<bool> {
        let exec = DockerExec::new(self.docker.clone(), container::name(id));
        let ready = async {
            loop {
                if exec.run(&MARKED_READY).await? == 0 {
                    return Ok(());
                }
                tokio::time::sleep(READY_POLL).await;
            }
        };
        match tokio::time::timeout(patience, ready).await {
            Ok(ready) => ready.map(|()| true),
            Err(_) => Ok(false),
        }
    }
}

fn api_version(version: &str) -> Option<(u32, u32)> {
    let (major, minor) = version.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Holds `wakes` for a start of `id`, logging how long it waited when another start held it.
async fn waking<'a>(wakes: &'a Mutex<()>, id: &SandboxId) -> MutexGuard<'a, ()> {
    if let Ok(held) = wakes.try_lock() {
        return held;
    }
    let began = Instant::now();
    let held = wakes.lock().await;
    let ms = began.elapsed().as_millis();
    info!(sandbox = %id.0, ms, "a wake waited on the running limit");
    held
}

fn missing(id: &SandboxId) -> Error {
    Error::NotFound(format!("sandbox {}", id.0))
}

/// Logs `operation` on the sandbox: done at debug, failed at warn with the reason. A refusal,
/// such as the running limit, is its caller's to log.
fn logged<T>(operation: &str, id: &SandboxId, result: Result<T>) -> Result<T> {
    match &result {
        Ok(_) => debug!(%operation, sandbox = %id.0, "a Docker operation succeeded"),
        Err(error) if !error.is_refusal() => {
            let reason = error.to_string();
            warn!(%operation, sandbox = %id.0, reason, "a Docker operation failed");
        }
        Err(_) => {}
    }
    result
}

#[async_trait]
impl SandboxEngine for DockerEngine {
    async fn create(&self, id: &SandboxId, spec: &SandboxSpec) -> Result<()> {
        let created = async {
            if self.inspect(id).await?.is_some() {
                return Ok(());
            }
            let registries = self.logins.registries().await?;
            image::ensure_present(&self.docker, &spec.image, &registries).await?;
            let _publishing = self.wakes.lock().await;
            let definition = container::Definition::new(id, spec, self.free_address().await?)?;
            self.refuse_taken(id, &definition).await?;
            self.docker
                .create_volume(container::volume(id, spec))
                .await
                .map_err(|err| Error::internal("create home volume", err))?;
            let body = container::body(id, &definition, &self.wiring());
            self.create_container(&container::name(id), body).await
        };
        logged("create", id, created.await)
    }

    async fn start(
        &self,
        id: &SandboxId,
        spec: Option<&SandboxSpec>,
        boot: Boot,
        deadline: Duration,
    ) -> Result<Started> {
        let started = async {
            let called = Instant::now();
            let (current, booted) = {
                let _waking = waking(&self.wakes, id).await;
                let mut current = self.settled(id).await?.ok_or_else(|| missing(id))?;
                let booted = !status::is_running(&current);
                if booted {
                    current = Box::pin(self.boot(id, spec, current, &boot)).await?;
                }
                (current, booted)
            };
            // A container running since before it marked its readiness takes no session until its
            // next start, which the session's refusal says.
            let patience = deadline.saturating_sub(called.elapsed());
            let readiness = if !container::marks_readiness(&current)
                || self.wait_until_ready(id, patience).await?
            {
                Readiness::Ready
            } else {
                Readiness::Waking
            };
            Ok(Started { readiness, booted })
        };
        logged("start", id, started.await)
    }

    async fn stop(&self, id: &SandboxId) -> Result<()> {
        let stopped = async {
            let connector = container::connector_name(id);
            match self.docker.stop_container(&connector, None).await {
                Err(err) if !is_not_found(&err) => {
                    return Err(Error::internal(format!("stop {connector}"), err));
                }
                _ => {}
            }
            let name = container::name(id);
            match self.docker.stop_container(&name, None).await {
                Err(err) if is_not_found(&err) => Err(missing(id)),
                stopped => stopped.map_err(|err| Error::internal(format!("stop {name}"), err)),
            }
        };
        logged("stop", id, stopped.await)
    }

    async fn delete(&self, id: &SandboxId) -> Result<()> {
        let deleted = async {
            for name in [
                container::connector_name(id),
                container::name(id),
                container::replacement_name(id),
            ] {
                self.remove(&name, true).await?;
            }
            let volume = container::volume_name(id);
            match self
                .docker
                .remove_volume(&volume, None::<RemoveVolumeOptions>)
                .await
            {
                Err(err) if !is_not_found(&err) => {
                    Err(Error::internal(format!("remove volume {volume}"), err))
                }
                _ => Ok(()),
            }
        };
        logged("delete", id, deleted.await)
    }

    async fn status(&self, id: &SandboxId) -> Result<SandboxStatus> {
        let observed = self.inspect(id).await;
        observed
            .and_then(|current| status::map(id, current.as_ref()))
            .inspect_err(|err| {
                if !matches!(err, Error::NotFound(_)) {
                    warn!(sandbox = id.0.as_str(), error = %err, "could not read sandbox status");
                }
            })
    }

    async fn inspect(&self, id: &SandboxId) -> Result<Inspection> {
        inspection::observe(&self.docker, id)
            .await
            .map(inspection::describe)
    }

    async fn reach(&self, id: &SandboxId) -> Result<Option<Reached>> {
        Ok(self
            .inspect(id)
            .await?
            .as_ref()
            .and_then(container::reached))
    }

    async fn private_address(&self, id: &SandboxId, _ports: &[Port]) -> Result<Ipv4Addr> {
        let current = self.inspect(id).await?.ok_or_else(|| missing(id))?;
        container::private_address(&current)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use corral_core::domain::SandboxId;
    use corral_core::fakes::Logs;
    use tokio::sync::Mutex;

    use super::waking;

    #[tokio::test]
    async fn a_wake_that_waits_for_another_is_logged_with_its_wait() {
        let wakes = Mutex::default();
        let logs = Logs::capture();
        let first = waking(&wakes, &SandboxId("adam-main-1a2b3c".to_owned())).await;
        assert!(logs.lines().is_empty(), "{:#?}", logs.lines());
        let second = async {
            drop(waking(&wakes, &SandboxId("eve-main-4d5e6f".to_owned())).await);
        };
        let release = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(first);
        };
        tokio::join!(second, release);

        let waited = logs.one("a wake waited on the running limit");
        assert!(waited.starts_with(" INFO"), "{waited}");
        let ms: u64 = waited.split(" ms=").nth(1).unwrap().parse().unwrap();
        assert!(waited.contains(" sandbox=eve-main-4d5e6f "), "{waited}");
        assert!(ms >= 50, "{waited}");
    }
}
