use std::future::Future;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use corral_core::domain::{
    Allocation, FileMode, Handle, HomeFile, HomeFiles, HomePath, Port, ReachRequest, Reached,
    Resources, SandboxId, SandboxName, SandboxStatus, UserId, VariableName,
};
use corral_core::ports::labels::SANDBOX_ID;
use corral_core::ports::{
    Boot, EventKind, Inspection, Readiness, RunningLimit, SandboxEngine, SandboxSpec,
    SandboxStreams, VariableMap,
};
use corral_core::{Error, Result};
use corral_engine_agent_sandbox::{
    AgentSandboxConfig, AgentSandboxEngine, PodStreams, ReachConfig,
};
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod, Secret, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use kube::api::{
    ApiResource, AttachParams, DeleteParams, DynamicObject, GroupVersionKind, ListParams, Patch,
    PatchParams,
};
use kube::{Api, Client};
use secrecy::{SecretSlice, SecretString};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::sync::{Barrier, Mutex};
use tokio::task::JoinSet;
use tokio_util::compat::FuturesAsyncReadCompatExt;

const READY_WITHIN: Duration = Duration::from_secs(180);
const GONE_WITHIN: Duration = Duration::from_secs(120);

struct Fixed(usize);

#[async_trait]
impl RunningLimit for Fixed {
    async fn max_running(&self) -> Result<usize> {
        Ok(self.0)
    }
}

// The tests share one namespace, and capacity checks span all of it.
static NAMESPACE: Mutex<()> = Mutex::const_new(());

struct Cluster {
    namespace: String,
    engine: Arc<AgentSandboxEngine>,
    streams: Arc<PodStreams>,
    sandboxes: Api<DynamicObject>,
    pods: Api<Pod>,
    secrets: Api<Secret>,
    claims: Api<PersistentVolumeClaim>,
    services: Api<Service>,
    endpoints: Api<EndpointSlice>,
}

impl Cluster {
    async fn connect(max_running: usize) -> Option<Self> {
        let Ok(namespace) = std::env::var("CORRAL_TEST_KUBE_NAMESPACE") else {
            assert!(
                std::env::var_os("CI").is_none(),
                "CI needs a kind cluster: run just e2e-kind, or tests/kind/up.sh with \
                 CORRAL_TEST_KUBE_NAMESPACE and KUBECONFIG set"
            );
            eprintln!("skipped: CORRAL_TEST_KUBE_NAMESPACE is not set (just e2e-kind sets it)");
            return None;
        };
        // A workspace build also compiles in aws-lc-rs, so rustls needs to be told which to use.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = Client::try_default().await.unwrap();
        let config = AgentSandboxConfig {
            namespace: namespace.clone(),
            service_account: "corral-sandbox".to_owned(),
            storage_class: None,
            overlay_image: checkout_image("CORRAL_OVERLAY_IMAGE"),
            image_pull_secrets: Vec::new(),
            reach: ReachConfig::default(),
            connector_resources: serde_json::from_value(json!({
                "requests": {"cpu": "50m", "memory": "64Mi"},
                "limits": {"memory": "256Mi"},
            }))
            .unwrap(),
        };
        let sandbox = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("agents.x-k8s.io", "v1beta1", "Sandbox"),
            "sandboxes",
        );
        Some(Self {
            engine: Arc::new(AgentSandboxEngine::new(
                client.clone(),
                config,
                Arc::new(Fixed(max_running)),
            )),
            streams: Arc::new(PodStreams::new(client.clone(), &namespace)),
            sandboxes: Api::namespaced_with(client.clone(), &namespace, &sandbox),
            pods: Api::namespaced(client.clone(), &namespace),
            secrets: Api::namespaced(client.clone(), &namespace),
            claims: Api::namespaced(client.clone(), &namespace),
            services: Api::namespaced(client.clone(), &namespace),
            endpoints: Api::namespaced(client, &namespace),
            namespace,
        })
    }

    /// Runs `argv` in the sandbox as the sandbox user, through the overlay's shell so that a
    /// missing program is exit 127, and returns its exit code and output.
    async fn exec(&self, id: &SandboxId, argv: &[&str]) -> (i32, String) {
        self.exec_in(id, "sandbox", "/opt/corral/bin/sh", argv)
            .await
    }

    /// Runs `argv` in the pod's container `container` through its `shell`, and returns its exit
    /// code and output.
    async fn exec_in(
        &self,
        id: &SandboxId,
        container: &str,
        shell: &str,
        argv: &[&str],
    ) -> (i32, String) {
        let argv: Vec<&str> = [shell, "-c", "exec \"$@\"", "sh"]
            .iter()
            .chain(argv)
            .copied()
            .collect();
        let params = AttachParams::default().container(container).stderr(false);
        let mut process = self.pods.exec(&id.0, argv, &params).await.unwrap();
        let mut stdout = Vec::new();
        if let Some(mut reader) = process.stdout() {
            reader.read_to_end(&mut stdout).await.unwrap();
        }
        let status = process.take_status().unwrap().await.unwrap();
        process.join().await.unwrap();
        let code = if status.status.as_deref() == Some("Success") {
            0
        } else {
            status
                .details
                .iter()
                .flat_map(|details| details.causes.iter().flatten())
                .find(|cause| cause.reason.as_deref() == Some("ExitCode"))
                .and_then(|cause| cause.message.as_deref()?.parse().ok())
                .unwrap_or_else(|| panic!("exec in {} failed: {status:?}", id.0))
        };
        (code, String::from_utf8_lossy(&stdout).into_owned())
    }

    /// An SSH session the way the gate opens one: OpenSSH to `corral-sshd`, run in the sandbox
    /// through the engine's stream, here behind a local port.
    async fn ssh_session(&self, id: &SandboxId, command: &str) -> Child {
        let (key, public) = key_pair();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (streams, id) = (self.streams.clone(), id.clone());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let argv = ["/opt/corral/libexec/corral-sshd", public.as_str()];
            let mut stream = streams.open(&id, &argv).await.unwrap().compat();
            let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
        });
        Command::new("ssh")
            .args(["-F", "/dev/null", "-i"])
            .arg(&key)
            .args(["-p", &port.to_string()])
            .args(["-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes"])
            .args([
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
            ])
            .args(["-o", "LogLevel=ERROR", "sandbox@127.0.0.1", command])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    async fn ssh(&self, id: &SandboxId, command: &str) -> (i32, String) {
        let output = self
            .ssh_session(id, command)
            .await
            .wait_with_output()
            .await
            .unwrap();
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    }

    async fn claim_names(&self, id: &SandboxId) -> Vec<String> {
        let selector = ListParams::default().labels(&format!("{SANDBOX_ID}={}", id.0));
        let claims = self.claims.list(&selector).await.unwrap();
        claims
            .items
            .into_iter()
            .filter_map(|claim| claim.metadata.name)
            .collect()
    }

    async fn pod_uid(&self, id: &SandboxId) -> Option<String> {
        let pod = self.pods.get_opt(&id.0).await.unwrap()?;
        pod.metadata.uid
    }

    async fn set_pod_finalizers(&self, id: &SandboxId, finalizers: Value) {
        let patch = json!({"metadata": {"finalizers": finalizers}});
        self.pods
            .patch(&id.0, &PatchParams::default(), &Patch::Merge(patch))
            .await
            .unwrap();
    }

    async fn state(&self, id: &SandboxId) -> SandboxStatus {
        self.engine.status(id).await.unwrap()
    }

    async fn create(&self, name: &str) -> SandboxId {
        let spec = spec(name);
        let id = SandboxId::generate(&spec.owner, &spec.name);
        self.engine.create(&id, &spec).await.unwrap();
        id
    }

    async fn wake(&self, id: &SandboxId, pairs: &[(&str, &str)]) {
        let started = self
            .engine
            .start(id, None, boot(pairs), READY_WITHIN)
            .await
            .unwrap();
        assert_eq!(started.readiness, Readiness::Ready);
        assert_eq!(self.state(id).await, SandboxStatus::Running);
    }

    async fn home_marker(&self, id: &SandboxId) -> String {
        let (code, contents) = self
            .exec(id, &["cat", "/home/sandbox/corral-test-marker"])
            .await;
        assert_eq!(code, 0);
        contents
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sandbox_lifecycle_against_agent_sandbox() {
    let _namespace = NAMESPACE.lock().await;
    let Some(cluster) = Cluster::connect(1).await else {
        return;
    };
    let cluster = Arc::new(cluster);

    let id = cluster.create("main").await;
    let scenario = tokio::spawn(lifecycle(cluster.clone(), id.clone())).await;
    cluster.engine.delete(&id).await.unwrap();
    if let Err(failure) = scenario {
        std::panic::resume_unwind(failure.into_panic());
    }

    wait_until("sandbox, secret and claim removed", GONE_WITHIN, || async {
        cluster.sandboxes.get_opt(&id.0).await.unwrap().is_none()
            && cluster
                .secrets
                .get_opt(&format!("{}-env", id.0))
                .await
                .unwrap()
                .is_none()
            && cluster
                .secrets
                .get_opt(&format!("{}-home", id.0))
                .await
                .unwrap()
                .is_none()
            && cluster.claim_names(&id).await.is_empty()
    })
    .await;
    cluster.engine.delete(&id).await.unwrap();
    assert!(matches!(
        cluster.engine.status(&id).await,
        Err(Error::NotFound(_))
    ));
}

async fn lifecycle(cluster: Arc<Cluster>, id: SandboxId) {
    assert_eq!(cluster.state(&id).await, SandboxStatus::Sleeping);
    cluster.engine.create(&id, &spec("main")).await.unwrap();
    cluster.wake(&id, &[("FOO_TOKEN", "one")]).await;
    backing_objects_are_owned_by_the_sandbox(&cluster, &id).await;
    sessions_run_as_the_sandbox_user_with_their_variables(&cluster, &id).await;
    sleep_keeps_home_and_wake_applies_new_env(&cluster, &id).await;
    stop_then_start_applies_new_env(&cluster, &id).await;
    a_stream_into_the_pod_ends_when_the_pod_is_replaced(&cluster, &id).await;
    a_wake_while_stopping_lets_the_stop_finish(&cluster, &id).await;
}

async fn backing_objects_are_owned_by_the_sandbox(cluster: &Cluster, id: &SandboxId) {
    let sandbox = cluster.sandboxes.get(&id.0).await.unwrap();
    let pod = cluster.pods.get(&id.0).await.unwrap();
    let controller = pod
        .metadata
        .owner_references
        .iter()
        .flatten()
        .find(|owner| owner.controller == Some(true))
        .unwrap();
    assert_eq!(
        (controller.kind.as_str(), &controller.name),
        ("Sandbox", &id.0)
    );
    assert_eq!(Some(&controller.uid), sandbox.metadata.uid.as_ref());
    assert_eq!(cluster.claim_names(id).await, [format!("home-{}", id.0)]);
}

async fn sessions_run_as_the_sandbox_user_with_their_variables(cluster: &Cluster, id: &SandboxId) {
    assert_eq!(
        cluster.exec(id, &["id", "-u"]).await,
        (0, "1000\n".to_owned())
    );
    assert_eq!(
        cluster
            .exec(id, &["sh", "-c", "id -un; echo $HOME; sudo -n id -un; pwd"])
            .await,
        (
            0,
            "sandbox\n/home/sandbox\nroot\n/home/sandbox\n".to_owned()
        ),
        "the overlay's account files make uid 1000 the sandbox user, with passwordless sudo"
    );
    assert_eq!(
        cluster.ssh(id, SHELL_AND_GROUPS).await,
        (0, "1000\n/bin/bash\n5\n".to_owned()),
        "every session has its own group alone, and a SHELL naming a bash"
    );
    assert_eq!(
        cluster
            .exec(id, &["sh", "-c", "corral help | head -n 1"])
            .await,
        (
            0,
            "corral acts on the Corral sandbox it runs in.\n".to_owned()
        ),
        "the overlay's commands are on PATH"
    );
    assert_eq!(
        cluster.ssh(id, "printenv FOO_TOKEN").await,
        (0, "one\n".to_owned()),
        "a session gets the sandbox's variables"
    );
    assert_eq!(cluster.ssh(id, "exit 3").await, (3, String::new()));
    assert_eq!(
        cluster.exec(id, &["printenv", "FOO_TOKEN"]).await.0,
        1,
        "the variables reach sessions alone"
    );
    assert_eq!(cluster.exec(id, &["corral-no-such-command"]).await.0, 127);
    assert_eq!(
        cluster.exec(id, &["sh", "-c", HOME_FILE_LISTING]).await,
        (
            0,
            "600 1000 1000 /home/sandbox/.config/corral test/token\n\
             755 1000 1000 /home/sandbox/.config/corral test\n\
             one\n"
                .to_owned()
        ),
        "the home files are written as the sandbox user"
    );
    assert_ne!(
        cluster
            .exec(id, &["test", "-e", "/etc/corral/home-files/manifest"])
            .await
            .0,
        0,
        "only the home init step sees the staged files"
    );
}

const SHELL_AND_GROUPS: &str = r#"id -G; echo $SHELL; "$SHELL" -c 'echo $BASH_VERSION' | cut -c1"#;

const HOME_FILE_LISTING: &str = "cd /home/sandbox/.config && \
    stat -c '%a %u %g %n' \"$PWD/corral test/token\" \"$PWD/corral test\" && \
    cat 'corral test/token' && echo";

async fn home_file(cluster: &Cluster, id: &SandboxId) -> String {
    let (code, contents) = cluster
        .exec(id, &["cat", "/home/sandbox/.config/corral test/token"])
        .await;
    assert_eq!(code, 0);
    contents
}

async fn sleep_keeps_home_and_wake_applies_new_env(cluster: &Cluster, id: &SandboxId) {
    let marker = ["sh", "-c", "echo kept > /home/sandbox/corral-test-marker"];
    assert_eq!(cluster.exec(id, &marker).await.0, 0);
    let edit = [
        "sh",
        "-c",
        "echo edited > '/home/sandbox/.config/corral test/token'",
    ];
    assert_eq!(cluster.exec(id, &edit).await.0, 0);
    cluster.engine.stop(id).await.unwrap();
    assert_eq!(cluster.state(id).await, SandboxStatus::Sleeping);
    assert_eq!(
        cluster.pod_uid(id).await,
        None,
        "stop returns once the pod is gone"
    );
    cluster.engine.stop(id).await.unwrap();

    concurrent_starts_never_exceed_max_running(cluster).await;

    cluster.wake(id, &[("FOO_TOKEN", "two")]).await;
    assert_eq!(cluster.home_marker(id).await, "kept\n");
    assert_eq!(home_file(cluster, id).await, "two");
    assert_eq!(
        cluster.ssh(id, "printenv FOO_TOKEN").await,
        (0, "two\n".to_owned())
    );
    assert_eq!(cluster.claim_names(id).await, [format!("home-{}", id.0)]);
}

async fn stop_then_start_applies_new_env(cluster: &Cluster, id: &SandboxId) {
    let before = cluster.pod_uid(id).await.unwrap();
    let three = [("FOO_TOKEN", "three")];
    cluster.engine.stop(id).await.unwrap();
    cluster.wake(id, &three).await;
    assert_ne!(cluster.pod_uid(id).await.unwrap(), before);
    assert_eq!(
        cluster.ssh(id, "printenv FOO_TOKEN").await,
        (0, "three\n".to_owned())
    );
    assert_eq!(home_file(cluster, id).await, "three");
    assert_eq!(cluster.home_marker(id).await, "kept\n");
}

async fn a_stream_into_the_pod_ends_when_the_pod_is_replaced(cluster: &Cluster, id: &SandboxId) {
    let before = cluster.pod_uid(id).await.unwrap();
    let (_, public) = key_pair();
    let argv = ["/opt/corral/libexec/corral-sshd", public.as_str()];
    let mut stream = cluster.streams.open(id, &argv).await.unwrap().compat();
    let mut banner = [0; 8];
    stream.read_exact(&mut banner).await.unwrap();
    assert_eq!(&banner, b"SSH-2.0-");
    let reading = tokio::spawn(async move {
        let ended = stream.read_to_end(&mut Vec::new()).await.map(drop);
        (Instant::now(), ended)
    });
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!reading.is_finished(), "the stream ended on its own");

    let restarted = Instant::now();
    cluster.engine.stop(id).await.unwrap();
    cluster.wake(id, &[("FOO_TOKEN", "three")]).await;
    assert_ne!(cluster.pod_uid(id).await.unwrap(), before);
    let (ended, how) = tokio::time::timeout(Duration::from_mins(1), reading)
        .await
        .expect("the stream was still open a minute after the restart")
        .unwrap();
    let after = ended.duration_since(restarted);
    eprintln!("the stream ended {after:?} after the restart began: {how:?}");
    assert!(after <= Duration::from_secs(15), "it ended {after:?} after");
}

// An SSH client that reconnects as soon as its session drops, as Herdr does, wakes the sandbox
// again while a restart is still stopping it. The finalizer holds the old pod in Terminating, as a
// slow volume detach does, so the wake lands before it is gone.
async fn a_wake_while_stopping_lets_the_stop_finish(cluster: &Cluster, id: &SandboxId) {
    let before = cluster.pod_uid(id).await.unwrap();
    cluster
        .set_pod_finalizers(id, json!(["corral.test/hold"]))
        .await;
    let stopping = {
        let engine = cluster.engine.clone();
        let id = id.clone();
        tokio::spawn(async move { engine.stop(&id).await })
    };
    wait_until("the pod to start terminating", GONE_WITHIN, || async {
        let pod = cluster.pods.get(&id.0).await.unwrap();
        pod.metadata.deletion_timestamp.is_some()
    })
    .await;
    let waking = {
        let engine = cluster.engine.clone();
        let id = id.clone();
        tokio::spawn(async move {
            engine
                .start(&id, None, boot(&[("FOO_TOKEN", "four")]), READY_WITHIN)
                .await
        })
    };
    wait_until("the wake to resume the sandbox", GONE_WITHIN, || async {
        let sandbox = cluster.sandboxes.get(&id.0).await.unwrap();
        sandbox.data["spec"]["operatingMode"] == "Running"
    })
    .await;
    cluster.set_pod_finalizers(id, Value::Null).await;

    assert!(matches!(
        waking.await.unwrap(),
        Ok(started) if matches!(started.readiness, Readiness::Ready) && started.booted
    ));
    stopping.await.unwrap().unwrap();
    assert_ne!(cluster.pod_uid(id).await.unwrap(), before);
    assert_eq!(cluster.state(id).await, SandboxStatus::Running);
    assert_eq!(
        cluster.ssh(id, "printenv FOO_TOKEN").await,
        (0, "four\n".to_owned())
    );
    assert_eq!(home_file(cluster, id).await, "four");
}

// Runs while every other sandbox in the namespace sleeps, with max_running = 1.
async fn concurrent_starts_never_exceed_max_running(cluster: &Cluster) {
    let mut ids = Vec::new();
    for name in ["second", "third", "fourth", "fifth"] {
        ids.push(cluster.create(name).await);
    }
    // Each task opens its own API connection before the race, so no start waits on a handshake.
    let barrier = Arc::new(Barrier::new(ids.len()));
    let mut starts = JoinSet::new();
    for id in ids.clone() {
        let engine = cluster.engine.clone();
        let barrier = barrier.clone();
        starts.spawn(async move {
            engine.status(&id).await.unwrap();
            barrier.wait().await;
            engine
                .start(&id, None, Boot::default(), Duration::ZERO)
                .await
        });
    }
    let mut outcomes = Vec::new();
    while let Some(outcome) = starts.join_next().await {
        outcomes.push(outcome.unwrap());
    }
    let mut running = 0;
    for id in &ids {
        let sandbox = cluster.sandboxes.get(&id.0).await.unwrap();
        if sandbox.data["spec"]["operatingMode"] == "Running" {
            running += 1;
        }
    }
    let refused = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Err(Error::LimitReached(_))))
        .count();
    for id in &ids {
        cluster.engine.delete(id).await.unwrap();
    }
    assert_eq!((refused, running), (ids.len() - 1, 1), "{outcomes:?}");
    wait_until("the extra sandboxes removed", GONE_WITHIN, || async {
        for id in &ids {
            if cluster.sandboxes.get_opt(&id.0).await.unwrap().is_some() {
                return false;
            }
        }
        true
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_from_stopped_replaces_an_outdated_pod_template() {
    let _namespace = NAMESPACE.lock().await;
    let Some(cluster) = Cluster::connect(1).await else {
        return;
    };
    let cluster = Arc::new(cluster);
    let id = cluster.create("outdated").await;
    let scenario = tokio::spawn(outdated(cluster.clone(), id.clone())).await;
    cluster.engine.delete(&id).await.unwrap();
    if let Err(failure) = scenario {
        std::panic::resume_unwind(failure.into_panic());
    }
    wait_until("the outdated sandbox removed", GONE_WITHIN, || async {
        cluster.sandboxes.get_opt(&id.0).await.unwrap().is_none()
    })
    .await;
}

async fn outdated(cluster: Arc<Cluster>, id: SandboxId) {
    cluster.wake(&id, &[("FOO_TOKEN", "one")]).await;
    let marker = ["sh", "-c", "echo kept > /home/sandbox/corral-test-marker"];
    assert_eq!(cluster.exec(&id, &marker).await.0, 0);
    cluster.engine.stop(&id).await.unwrap();

    // What Corral made before it wrote home files: no home-init, no home Secret, and an env var
    // it has since dropped.
    let sandbox = cluster.sandboxes.get(&id.0).await.unwrap();
    let mut template = sandbox.data["spec"]["podTemplate"].clone();
    let pod = &mut template["spec"];
    pod.as_object_mut().unwrap().remove("initContainers");
    pod["volumes"]
        .as_array_mut()
        .unwrap()
        .retain(|volume| volume["name"] != "home-files");
    pod["containers"][0]["env"] = json!([{"name": "CORRAL_RETIRED", "value": "1"}]);
    let outdate: json_patch::Patch = serde_json::from_value(json!([
        {"op": "replace", "path": "/spec/podTemplate", "value": template},
    ]))
    .unwrap();
    cluster
        .sandboxes
        .patch(&id.0, &PatchParams::default(), &Patch::Json::<()>(outdate))
        .await
        .unwrap();
    cluster
        .secrets
        .delete(&format!("{}-home", id.0), &DeleteParams::default())
        .await
        .unwrap();

    cluster.wake(&id, &[("FOO_TOKEN", "two")]).await;
    assert_eq!(cluster.home_marker(&id).await, "kept\n");
    assert_eq!(
        home_file(&cluster, &id).await,
        "two",
        "the home files arrive through the home-init the template has now"
    );
    assert_ne!(
        cluster.exec(&id, &["printenv", "CORRAL_RETIRED"]).await.0,
        0,
        "what the template no longer has is gone"
    );

    let running = cluster.pod_uid(&id).await;
    cluster.wake(&id, &[("FOO_TOKEN", "three")]).await;
    assert_eq!(
        cluster.pod_uid(&id).await,
        running,
        "a running sandbox is left as it is"
    );

    cluster.engine.stop(&id).await.unwrap();
    let mut larger = spec("outdated");
    larger.resources.memory_bytes = Allocation::new(128 << 20, 2 << 30).unwrap();
    let started = cluster
        .engine
        .start(
            &id,
            Some(&larger),
            boot(&[("FOO_TOKEN", "four")]),
            READY_WITHIN,
        )
        .await
        .unwrap();
    assert!(matches!(started.readiness, Readiness::Ready) && started.booted);
    let pod = cluster.pods.get(&id.0).await.unwrap();
    let limits = pod.spec.unwrap().containers[0]
        .resources
        .clone()
        .unwrap()
        .limits
        .unwrap();
    assert_eq!(
        limits["memory"].0, "2147483648",
        "a start from stopped takes the spec it is given"
    );
    assert_eq!(cluster.home_marker(&id).await, "kept\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn reach_makes_a_service_whose_address_is_pending_without_a_pool() {
    let _namespace = NAMESPACE.lock().await;
    let Some(cluster) = Cluster::connect(1).await else {
        return;
    };
    let cluster = Arc::new(cluster);
    let id = cluster.create("reached").await;
    let scenario = tokio::spawn(reach(cluster.clone(), id.clone())).await;
    cluster.engine.delete(&id).await.unwrap();
    if let Err(failure) = scenario {
        std::panic::resume_unwind(failure.into_panic());
    }
    let service = format!("{}-reach", id.0);
    wait_until(
        "the reached sandbox and its Service removed",
        GONE_WITHIN,
        || async {
            cluster.sandboxes.get_opt(&id.0).await.unwrap().is_none()
                && cluster.services.get_opt(&service).await.unwrap().is_none()
        },
    )
    .await;
}

// The kind harness has no load balancer, so the address stays pending.
async fn reach(cluster: Arc<Cluster>, id: SandboxId) {
    let service = format!("{}-reach", id.0);
    let ports = vec![
        Port::parse("8080/tcp").unwrap(),
        Port::parse("8080/udp").unwrap(),
    ];
    let reaching = SandboxSpec {
        reach: Some(ReachRequest::new(ports.clone()).unwrap()),
        ..spec("reached")
    };
    let pending = Some(Reached {
        address: None,
        ports,
    });
    assert_eq!(cluster.engine.reach(&id).await.unwrap(), None);

    let started = cluster
        .engine
        .start(&id, Some(&reaching), boot(&[]), READY_WITHIN)
        .await
        .unwrap();
    assert_eq!(started.readiness, Readiness::Ready);
    assert_eq!(cluster.engine.reach(&id).await.unwrap(), pending);
    let made = cluster.services.get(&service).await.unwrap();
    assert_eq!(
        made.spec.and_then(|spec| spec.type_).as_deref(),
        Some("LoadBalancer")
    );
    let sandbox = cluster.sandboxes.get(&id.0).await.unwrap();
    let owner = made.metadata.owner_references.unwrap_or_default();
    assert_eq!(
        owner
            .iter()
            .map(|owner| (owner.kind.as_str(), owner.uid.as_str()))
            .collect::<Vec<_>>(),
        [("Sandbox", sandbox.metadata.uid.as_deref().unwrap())],
        "the Service goes with its Sandbox"
    );
    let selected = ListParams::default().labels(&format!("kubernetes.io/service-name={service}"));
    wait_until(
        "the Service to select the sandbox's pod",
        READY_WITHIN,
        || async {
            let slices = cluster.endpoints.list(&selected).await.unwrap();
            slices
                .items
                .iter()
                .flat_map(|slice| slice.endpoints.iter().flatten())
                .filter_map(|endpoint| endpoint.target_ref.as_ref()?.name.as_deref())
                .any(|pod| pod == id.0)
        },
    )
    .await;

    cluster.engine.stop(&id).await.unwrap();
    assert_eq!(
        cluster.engine.reach(&id).await.unwrap(),
        pending,
        "asleep, a sandbox keeps its Service"
    );

    let started = cluster
        .engine
        .start(&id, Some(&spec("reached")), boot(&[]), READY_WITHIN)
        .await
        .unwrap();
    assert_eq!(started.readiness, Readiness::Ready);
    assert_eq!(cluster.engine.reach(&id).await.unwrap(), None);
    assert!(
        cluster.services.get_opt(&service).await.unwrap().is_none(),
        "a start without reach removes the Service"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn inspection_shows_what_runs_a_sandbox() {
    let _namespace = NAMESPACE.lock().await;
    let Some(cluster) = Cluster::connect(1).await else {
        return;
    };
    let cluster = Arc::new(cluster);
    let id = cluster.create("inspected").await;
    let scenario = tokio::spawn(inspection(cluster.clone(), id.clone())).await;
    cluster.engine.delete(&id).await.unwrap();
    if let Err(failure) = scenario {
        std::panic::resume_unwind(failure.into_panic());
    }
    wait_until("the inspected sandbox removed", GONE_WITHIN, || async {
        cluster.sandboxes.get_opt(&id.0).await.unwrap().is_none()
    })
    .await;
    let gone = cluster.engine.inspect(&id).await.unwrap();
    assert_eq!(fact(&gone, "Namespace"), Some(cluster.namespace.as_str()));
    for label in ["Sandbox", "Pod", "Image"] {
        assert_eq!(fact(&gone, label), None, "{label}");
    }
}

async fn inspection(cluster: Arc<Cluster>, id: SandboxId) {
    let claim = format!("home-{}", id.0);
    let image = spec("inspected").image;
    let asleep = cluster.engine.inspect(&id).await.unwrap();
    assert_eq!(fact(&asleep, "Sandbox"), Some(id.0.as_str()));
    assert_eq!(fact(&asleep, "Pod"), None);
    assert_eq!(fact(&asleep, "Node"), None);
    assert_eq!(fact(&asleep, "Image"), Some(image.as_str()));

    cluster.wake(&id, &[]).await;
    let running = cluster.engine.inspect(&id).await.unwrap();
    let node = cluster
        .pods
        .get(&id.0)
        .await
        .unwrap()
        .spec
        .unwrap()
        .node_name
        .unwrap();
    for (label, value) in [
        ("Namespace", cluster.namespace.as_str()),
        ("Sandbox", &id.0),
        ("Pod", &id.0),
        ("Node", node.as_str()),
        ("Phase", "Running"),
        ("Restarts", "0"),
        ("Image", &image),
        ("Home volume claim", &claim),
        ("Home volume phase", "Bound"),
        ("Condition Ready", "True"),
    ] {
        assert_eq!(fact(&running, label), Some(value), "{label}: {running:#?}");
    }
    let present = |label: &str| fact(&running, label).unwrap_or_else(|| panic!("no {label}"));
    assert!(present("Sandbox ready").starts_with("True: DependenciesReady"));
    assert!(present("Container state").starts_with("Running since "));
    assert!(present("Pod started").ends_with(" UTC"));
    assert!(present("Image digest").starts_with("sha256:"));
    assert!(present("Home volume").starts_with("pvc-"));
    assert_eq!(fact(&running, "Home volume size"), Some("1Gi"));
    assert!(
        running
            .facts
            .iter()
            .all(|fact| fact.label != "Last termination")
    );
    present("Storage class");

    let times: Vec<_> = running.events.iter().map(|event| event.at).collect();
    assert!(times.is_sorted_by(|a, b| a >= b), "{times:?}");
    let pod = format!("Pod {}", id.0);
    assert!(
        running.events.iter().any(|event| event.object == pod
            && event.reason == "Started"
            && event.kind == EventKind::Normal),
        "{:#?}",
        running.events
    );

    cluster.engine.stop(&id).await.unwrap();
    let stopped = cluster.engine.inspect(&id).await.unwrap();
    assert_eq!(fact(&stopped, "Pod"), None);
    assert_eq!(fact(&stopped, "Home volume claim"), Some(claim.as_str()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sandbox_whose_spec_has_a_connector_gets_one_beside_it() {
    let _namespace = NAMESPACE.lock().await;
    let Some(cluster) = Cluster::connect(1).await else {
        return;
    };
    let cluster = Arc::new(cluster);
    let id = cluster.create("exposing").await;
    let scenario = tokio::spawn(connector(cluster.clone(), id.clone())).await;
    cluster.engine.delete(&id).await.unwrap();
    if let Err(failure) = scenario {
        std::panic::resume_unwind(failure.into_panic());
    }
    wait_until("the exposing sandbox removed", GONE_WITHIN, || async {
        cluster.sandboxes.get_opt(&id.0).await.unwrap().is_none()
    })
    .await;
}

async fn connector(cluster: Arc<Cluster>, id: SandboxId) {
    let connected = SandboxSpec {
        connector: true,
        ..spec("exposing")
    };
    let mut first = boot(&[]);
    first.files.insert(
        HomePath::parse(".config/corral/sandbox.json").unwrap(),
        HomeFile {
            mode: FileMode::OWNER_ONLY,
            content: SecretSlice::from(
                br#"{"api": "http://corral.invalid", "web": "http://corral.invalid",
                     "sandbox": "exposing", "token": "corral_sbx_test", "repository": null}"#
                    .to_vec(),
            ),
        },
    );
    let started = cluster
        .engine
        .start(&id, Some(&connected), first, READY_WITHIN)
        .await
        .unwrap();
    assert!(matches!(started.readiness, Readiness::Ready) && started.booted);
    let containers = cluster
        .pods
        .get(&id.0)
        .await
        .unwrap()
        .spec
        .unwrap()
        .containers;
    let names: Vec<&str> = containers.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["sandbox", "connector"]);
    let resources = |index: usize| serde_json::to_value(&containers[index].resources).unwrap();
    assert_eq!(
        resources(1),
        json!({"requests": {"cpu": "50m", "memory": "64Mi"}, "limits": {"memory": "256Mi"}})
    );
    assert_eq!(
        resources(0),
        json!({
            "requests": {"cpu": "100m", "memory": "134217728"},
            "limits": {"cpu": "1", "memory": "1073741824"},
        }),
        "the sandbox keeps its own size, with the CPU limit as the API server writes it back"
    );
    wait_until("the connector running", READY_WITHIN, || async {
        let inspection = cluster.engine.inspect(&id).await.unwrap();
        fact(&inspection, "Connector").is_some_and(|state| state.starts_with("Running since "))
    })
    .await;
    let address = private_address(&cluster, &id).await;

    cluster.engine.stop(&id).await.unwrap();
    let started = cluster
        .engine
        .start(&id, Some(&spec("exposing")), boot(&[]), READY_WITHIN)
        .await
        .unwrap();
    assert!(matches!(started.readiness, Readiness::Ready) && started.booted);
    let containers = cluster
        .pods
        .get(&id.0)
        .await
        .unwrap()
        .spec
        .unwrap()
        .containers;
    let names: Vec<&str> = containers.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        ["sandbox"],
        "the next start from stopped without one has no connector"
    );
    let db = Port::parse("5432/tcp").unwrap();
    assert_eq!(
        cluster.engine.private_address(&id, &[db]).await.unwrap(),
        address,
        "the private address stays across sleep and wake"
    );
}

/// Asks for the sandbox's private address with one port, then another, and connects from the
/// connector to a listener in the sandbox through it, as `cloudflared` does.
async fn private_address(cluster: &Cluster, id: &SandboxId) -> std::net::Ipv4Addr {
    let (db, dns) = (
        Port::parse("5432/tcp").unwrap(),
        Port::parse("53/udp").unwrap(),
    );
    let address = cluster.engine.private_address(id, &[db]).await.unwrap();
    assert_eq!(
        cluster
            .engine
            .private_address(id, &[dns, db])
            .await
            .unwrap(),
        address,
        "the address stays as the ports change"
    );
    let service = cluster
        .services
        .get(&format!("{}-private", id.0))
        .await
        .unwrap();
    let spec = service.spec.unwrap();
    assert_eq!(spec.type_.as_deref(), Some("ClusterIP"));
    assert_eq!(
        spec.cluster_ip.as_deref(),
        Some(address.to_string().as_str())
    );
    let declared: Vec<(i32, Option<String>)> = spec
        .ports
        .unwrap_or_default()
        .into_iter()
        .map(|port| (port.port, port.protocol))
        .collect();
    assert_eq!(
        declared,
        [(53, Some("UDP".to_owned())), (5432, Some("TCP".to_owned()))]
    );
    let sandbox = cluster.sandboxes.get(&id.0).await.unwrap();
    let owners: Vec<String> = service
        .metadata
        .owner_references
        .unwrap_or_default()
        .into_iter()
        .map(|owner| format!("{} {}", owner.kind, owner.uid))
        .collect();
    assert_eq!(
        owners,
        [format!("Sandbox {}", sandbox.metadata.uid.unwrap())],
        "the Service goes with its Sandbox"
    );

    let listening = cluster
        .exec(
            id,
            &[
                "/opt/corral/bin/sh",
                "-c",
                "/opt/corral/bin/busybox nc -lk -p 5432 -e /opt/corral/bin/busybox echo reached \
                 </dev/null >/dev/null 2>&1 &",
            ],
        )
        .await;
    assert_eq!(listening.0, 0, "{listening:?}");
    let target = address.to_string();
    wait_until(
        "the connector to reach the sandbox at its private address",
        READY_WITHIN,
        || async {
            let dialed = cluster
                .exec_in(
                    id,
                    "connector",
                    "/bin/sh",
                    &["/bin/busybox", "nc", "-w", "5", &target, "5432"],
                )
                .await;
            dialed == (0, "reached\n".to_owned())
        },
    )
    .await;
    address
}

/// A key made for one session: its private key's path, and its public key as `corral-sshd` takes
/// it.
fn key_pair() -> (std::path::PathBuf, String) {
    let key = std::env::temp_dir().join(format!("corral-cluster-test-{}", uuid::Uuid::new_v4()));
    let made = std::process::Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .status()
        .unwrap();
    assert!(made.success());
    let public = std::fs::read_to_string(key.with_extension("pub")).unwrap();
    let public: Vec<&str> = public.split_whitespace().take(2).collect();
    let public = public.join(" ");
    (key, public)
}

fn fact<'a>(inspection: &'a Inspection, label: &str) -> Option<&'a str> {
    inspection
        .facts
        .iter()
        .find(|fact| fact.label == label)
        .and_then(|fact| fact.value.as_deref())
}

async fn wait_until<F, Fut>(what: &str, within: Duration, mut done: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let started = tokio::time::Instant::now();
    while !done().await {
        assert!(started.elapsed() < within, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// The image `variable` names, or this checkout's build of it, as tests/checkout.sh names both.
fn checkout_image(variable: &str) -> String {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/checkout.sh");
    let named = std::process::Command::new(script)
        .arg(variable)
        .output()
        .expect("run tests/checkout.sh");
    assert!(
        named.status.success(),
        "tests/checkout.sh {variable} failed"
    );
    String::from_utf8(named.stdout).unwrap().trim().to_owned()
}

fn spec(name: &str) -> SandboxSpec {
    SandboxSpec {
        owner: Handle::parse("corral-test").unwrap(),
        user: UserId(uuid::Uuid::nil()),
        name: SandboxName::parse(name).unwrap(),
        image: checkout_image("CORRAL_SANDBOX_IMAGE"),
        resources: Resources {
            cpu_millis: Allocation::new(100, 1000).unwrap(),
            memory_bytes: Allocation::new(128 << 20, 1 << 30).unwrap(),
            home_bytes: NonZeroU64::new(1 << 30).unwrap(),
        },
        reach: None,
        connector: false,
    }
}

/// The pairs as the env, and `FOO_TOKEN`'s value as a home file too.
fn boot(pairs: &[(&str, &str)]) -> Boot {
    let token = pairs
        .iter()
        .find(|(name, _)| *name == "FOO_TOKEN")
        .map_or("", |(_, value)| *value);
    let file = HomeFile {
        mode: FileMode::OWNER_ONLY,
        content: SecretSlice::from(token.as_bytes().to_vec()),
    };
    Boot {
        env: env(pairs),
        files: HomeFiles::from([(HomePath::parse(".config/corral test/token").unwrap(), file)]),
    }
}

fn env(pairs: &[(&str, &str)]) -> VariableMap {
    pairs
        .iter()
        .map(|(name, value)| {
            (
                VariableName::parse(name).unwrap(),
                SecretString::from(*value),
            )
        })
        .collect()
}
