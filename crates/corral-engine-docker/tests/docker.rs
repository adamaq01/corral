use std::collections::BTreeMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, TcpStream, UdpSocket};
use std::num::NonZeroU64;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use corral_core::domain::{
    Allocation, FileMode, Handle, HomeFile, HomeFiles, HomePath, Port, Protocol, ReachRequest,
    Reached, Resources, SandboxId, SandboxName, SandboxStatus, UserId, VariableName,
};
use corral_core::fakes::{FakeRegistry, Logs};
use corral_core::ports::{
    Boot, EventKind, Inspection, Readiness, RunningLimit, SandboxEngine, SandboxSpec,
    SandboxStreams, VariableMap,
};
use corral_core::{Error, Result};
use corral_engine_docker::{DockerConfig, DockerEngine, DockerStreams};
use secrecy::{SecretSlice, SecretString};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio_util::compat::FuturesAsyncReadCompatExt;

const WAKE: Duration = Duration::from_secs(60);
/// The address the host answers on for the home network, in the engine the tests connect.
const HOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

struct Fixed(usize);

#[async_trait]
impl RunningLimit for Fixed {
    async fn max_running(&self) -> Result<usize> {
        Ok(self.0)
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

fn image() -> String {
    checkout_image("CORRAL_SANDBOX_IMAGE")
}

fn overlay() -> String {
    checkout_image("CORRAL_OVERLAY_IMAGE")
}

fn docker(args: &[&str]) -> Output {
    Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run docker")
}

fn docker_ok(args: &[&str]) -> String {
    let output = docker(args);
    assert!(
        output.status.success(),
        "docker {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned()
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

fn token(token: &str) -> VariableMap {
    env(&[("FOO_TOKEN", token)])
}

fn spec(name: &str) -> SandboxSpec {
    SandboxSpec {
        owner: Handle::parse("adam").unwrap(),
        user: UserId(uuid::Uuid::nil()),
        name: SandboxName::parse(name).unwrap(),
        image: image(),
        resources: Resources {
            cpu_millis: Allocation::new(250, 1000).unwrap(),
            memory_bytes: Allocation::new(256 << 20, 1 << 30).unwrap(),
            home_bytes: NonZeroU64::new(1 << 30).unwrap(),
        },
        reach: None,
        connector: false,
    }
}

fn container_name(id: &SandboxId) -> String {
    format!("corral-{}", id.0)
}

fn exists(kind: &str, name: &str) -> bool {
    docker(&[kind, "inspect", name]).status.success()
}

fn docker_answers(args: &[&str]) -> bool {
    Command::new("docker")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// A network for the sandboxes the test makes, which the gate reaches through Docker, made by the
/// first engine the test connects as Corral makes its own. Everything it and the sandboxes it
/// records create is removed when it drops, even after a failed assertion.
struct Lab {
    network: String,
    sandboxes: Mutex<Vec<SandboxId>>,
    streams: Arc<DockerStreams>,
    key: std::path::PathBuf,
    public_key: String,
}

impl Lab {
    fn open(test: &str) -> Option<Self> {
        for needed in [&image(), &overlay()] {
            if !docker_answers(&["image", "inspect", needed]) {
                assert!(
                    std::env::var_os("CI").is_none(),
                    "CI needs a Docker daemon and image {needed}"
                );
                eprintln!(
                    "skipped: no Docker daemon or image {needed} (tests/images.sh builds \
                     them, and just test-rust runs it)"
                );
                return None;
            }
        }
        let network = format!("corral-test-docker-{test}-{}", std::process::id());
        let key = std::env::temp_dir().join(format!("{network}-key"));
        let _ = std::fs::remove_file(&key);
        let made = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()
            .unwrap();
        assert!(made.success());
        let public_key = std::fs::read_to_string(key.with_extension("pub")).unwrap();
        let public_key = public_key
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        Some(Self {
            network,
            sandboxes: Mutex::default(),
            streams: Arc::new(DockerStreams::connect().unwrap()),
            key,
            public_key,
        })
    }

    async fn engine(&self, max_running: usize) -> Arc<DockerEngine> {
        self.engine_with(max_running, &overlay()).await
    }

    async fn engine_with(&self, max_running: usize, overlay: &str) -> Arc<DockerEngine> {
        let engine = DockerEngine::connect(
            DockerConfig {
                network: self.network.clone(),
                overlay_image: overlay.to_owned(),
                host_address: HOST,
                ..DockerConfig::default()
            },
            Arc::new(Fixed(max_running)),
            Arc::new(FakeRegistry::default()),
        )
        .await
        .unwrap();
        Arc::new(engine)
    }

    async fn create(&self, engine: &DockerEngine, name: &str) -> SandboxId {
        self.create_from(engine, &spec(name)).await
    }

    async fn create_from(&self, engine: &DockerEngine, spec: &SandboxSpec) -> SandboxId {
        let (id, created) = self.try_create(engine, spec).await;
        created.unwrap();
        id
    }

    /// The sandbox's id, recorded for removal whether or not the engine made it, and the outcome.
    async fn try_create(
        &self,
        engine: &DockerEngine,
        spec: &SandboxSpec,
    ) -> (SandboxId, Result<()>) {
        let id = SandboxId::generate(&spec.owner, &spec.name);
        self.sandboxes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(id.clone());
        let created = engine.create(&id, spec).await;
        (id, created)
    }

    /// An SSH session the way the gate opens one: OpenSSH to `corral-sshd`, run in the sandbox
    /// through the engine's stream, here behind a local port.
    async fn ssh_session(&self, id: &SandboxId, command: &str) -> tokio::process::Child {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (streams, id, public_key) = (self.streams.clone(), id.clone(), self.public_key.clone());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let argv = ["/opt/corral/libexec/corral-sshd", public_key.as_str()];
            let mut stream = streams.open(&id, &argv).await.unwrap().compat();
            let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
        });
        tokio::process::Command::new("ssh")
            .args(["-F", "/dev/null", "-i"])
            .arg(&self.key)
            .args(["-p", &port.to_string()])
            .args(["-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes"])
            .args([
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
            ])
            .args(["-o", "LogLevel=ERROR", "sandbox@127.0.0.1", command])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    /// What `command` prints, its last line break left out, run in an SSH session.
    async fn ssh(&self, id: &SandboxId, command: &str) -> String {
        let output = self
            .ssh_session(id, command)
            .await
            .wait_with_output()
            .await
            .unwrap();
        assert!(output.status.success(), "ssh {command}: {output:?}");
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for id in self
            .sandboxes
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            let name = container_name(id);
            docker(&[
                "rm",
                "--force",
                &format!("{name}-connector"),
                &name,
                &format!("{name}-next"),
            ]);
            docker(&["volume", "rm", &format!("corral-home-{}", id.0)]);
        }
        docker(&["network", "rm", &self.network]);
        let _ = std::fs::remove_file(&self.key);
        let _ = std::fs::remove_file(self.key.with_extension("pub"));
    }
}

async fn state(engine: &DockerEngine, id: &SandboxId) -> SandboxStatus {
    engine.status(id).await.unwrap()
}

async fn wake(engine: &DockerEngine, id: &SandboxId, env: VariableMap) {
    wake_with(
        engine,
        id,
        Boot {
            env,
            ..Boot::default()
        },
    )
    .await;
}

/// Whether the start booted the sandbox.
async fn wake_with(engine: &DockerEngine, id: &SandboxId, boot: Boot) -> bool {
    let started = engine.start(id, None, boot, WAKE).await.unwrap();
    match started.readiness {
        Readiness::Ready => started.booted,
        Readiness::Waking => panic!("sandbox {} was not ready within {WAKE:?}", id.0),
    }
}

fn home_files(files: &[(&str, u32, &str)]) -> HomeFiles {
    files
        .iter()
        .map(|(path, mode, content)| {
            (
                HomePath::parse(path).unwrap(),
                HomeFile {
                    mode: FileMode::new(*mode).unwrap(),
                    content: SecretSlice::from(content.as_bytes().to_vec()),
                },
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sandbox_lifecycle_over_real_ssh() {
    let Some(lab) = Lab::open("lifecycle") else {
        return;
    };
    let engine = lab.engine(10).await;

    let id = lab.create(&engine, "main").await;
    let name = container_name(&id);
    assert_eq!(
        state(&engine, &id).await,
        SandboxStatus::Sleeping,
        "create only provisions"
    );
    engine.create(&id, &spec("main")).await.unwrap();
    let networks = docker_ok(&[
        "inspect",
        "--format",
        "{{range $network, $_ := .NetworkSettings.Networks}}{{$network}} {{end}}",
        &name,
    ]);
    assert_eq!(
        networks, lab.network,
        "a sandbox joins only the sandbox network"
    );

    wake(&engine, &id, VariableMap::new()).await;
    assert_eq!(state(&engine, &id).await, SandboxStatus::Running);
    assert_eq!(
        docker_ok(&["exec", &name, "/opt/corral/bin/busybox", "ps", "-o", "args"])
            .lines()
            .filter(|args| args.contains("sshd"))
            .count(),
        0,
        "no sshd runs in the sandbox"
    );
    assert_eq!(lab.ssh(&id, "id -un").await, "sandbox");
    assert_eq!(
        lab.ssh(&id, "env | grep ^CORRAL_; true").await,
        "",
        "no CORRAL_ variable reaches the session"
    );
    lab.ssh(&id, "echo kept > ~/persist-check").await;

    engine.stop(&id).await.unwrap();
    assert_eq!(state(&engine, &id).await, SandboxStatus::Sleeping);
    engine.stop(&id).await.unwrap();
    wake(&engine, &id, VariableMap::new()).await;
    assert_eq!(lab.ssh(&id, "cat ~/persist-check").await, "kept");

    engine.delete(&id).await.unwrap();
    assert!(!exists("container", &name));
    assert!(!exists("volume", &format!("corral-home-{}", id.0)));
    engine.delete(&id).await.unwrap();
    assert!(matches!(engine.status(&id).await, Err(Error::NotFound(_))));
    assert!(matches!(
        engine.start(&id, None, Boot::default(), WAKE).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(engine.stop(&id).await, Err(Error::NotFound(_))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn variables_apply_at_each_start_and_stay_out_of_the_container_config() {
    let Some(lab) = Lab::open("variables") else {
        return;
    };
    let engine = lab.engine(10).await;
    let id = lab.create(&engine, "main").await;
    let name = container_name(&id);
    let secret = |word: &str| format!("corral-test-{word}-{}", std::process::id());

    wake(&engine, &id, token(&secret("one"))).await;
    assert_eq!(lab.ssh(&id, "printenv FOO_TOKEN").await, secret("one"));
    lab.ssh(&id, "echo kept > ~/persist-check").await;

    engine.stop(&id).await.unwrap();
    wake(&engine, &id, token(&secret("two"))).await;
    assert_eq!(
        lab.ssh(&id, "printenv FOO_TOKEN; cat ~/persist-check")
            .await,
        format!("{}\nkept", secret("two")),
        "a start after a stop applies the changed variable and keeps the home"
    );

    wake(&engine, &id, token(&secret("ignored"))).await;
    assert_eq!(
        lab.ssh(&id, "printenv FOO_TOKEN").await,
        secret("two"),
        "a running sandbox keeps its variables"
    );

    let odd = r#"p#ss "word" it's $HOME \x\"#;
    engine.stop(&id).await.unwrap();
    wake(&engine, &id, env(&[("ODD_TOKEN", odd)])).await;
    assert_eq!(lab.ssh(&id, "printenv ODD_TOKEN").await, odd);
    assert_eq!(
        lab.ssh(&id, "printenv FOO_TOKEN; true").await,
        "",
        "a removed variable is gone"
    );

    let inspected = docker_ok(&["inspect", &name]);
    for word in ["one", "two", "ignored"] {
        assert!(
            !inspected.contains(&secret(word)),
            "{word} in docker inspect"
        );
    }
    assert!(!inspected.contains("ODD_TOKEN"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn home_files_are_written_at_each_start_from_stopped() {
    let Some(lab) = Lab::open("home-files") else {
        return;
    };
    let engine = lab.engine(10).await;
    let id = lab.create(&engine, "main").await;
    let boot = |files| Boot {
        env: VariableMap::new(),
        files: home_files(files),
    };
    let listing = "for f in .config/corral/sandbox.json '.config/corral' 'notes dir/notes.txt'; do \
                   stat -c '%a %U %G %n' ~/\"$f\"; done; cat ~/.config/corral/sandbox.json";

    let booted = wake_with(
        &engine,
        &id,
        boot(&[
            (".config/corral/sandbox.json", 0o600, "first"),
            ("notes dir/notes.txt", 0o644, "notes"),
        ]),
    )
    .await;
    assert!(booted);
    assert_eq!(
        lab.ssh(&id, listing).await,
        "600 sandbox sandbox /home/sandbox/.config/corral/sandbox.json\n\
         755 sandbox sandbox /home/sandbox/.config/corral\n\
         644 sandbox sandbox /home/sandbox/notes dir/notes.txt\n\
         first"
    );
    lab.ssh(
        &id,
        "echo edited > ~/.config/corral/sandbox.json && echo mine > ~/kept",
    )
    .await;

    let booted = wake_with(
        &engine,
        &id,
        boot(&[(".config/corral/sandbox.json", 0o600, "ignored")]),
    )
    .await;
    assert!(!booted, "a running sandbox is not booted again");
    assert_eq!(
        lab.ssh(&id, "cat ~/.config/corral/sandbox.json").await,
        "edited"
    );

    engine.stop(&id).await.unwrap();
    let booted = wake_with(
        &engine,
        &id,
        boot(&[(".config/corral/sandbox.json", 0o600, "second")]),
    )
    .await;
    assert!(booted);
    assert_eq!(
        lab.ssh(
            &id,
            "cat ~/.config/corral/sandbox.json ~/kept; test -e ~/'notes dir/notes.txt' || echo gone"
        )
        .await,
        "secondmine\ngone",
        "a start rewrites the files, removes those it no longer writes, and leaves the rest of \
         the home alone"
    );
    assert_eq!(
        lab.ssh(
            &id,
            "stat -c %a /etc/corral/home-files; cat /etc/corral/home-files/manifest"
        )
        .await,
        "700\n0 0600 .config/corral/sandbox.json"
    );
}

/// A container on the lab's network that serves one bare repository of one commit with
/// `git daemon`, removed when it drops. Declared after the lab, it drops before the network.
struct GitDaemon(String);

impl GitDaemon {
    fn serve(lab: &Lab) -> Self {
        let daemon = Self(format!("{}-git", lab.network));
        docker_ok(&[
            "run",
            "--detach",
            "--name",
            &daemon.0,
            "--network",
            &lab.network,
            "--user",
            "0",
            "--entrypoint",
            "sh",
            &image(),
            "-c",
            "set -e
             git init -q -b main /tmp/source
             echo hello > /tmp/source/README
             git -C /tmp/source add README
             git -C /tmp/source -c user.name=corral -c user.email=corral@example.com \\
               commit -q -m first
             git clone -q --bare /tmp/source /srv/repo.git
             exec git daemon --reuseaddr --export-all --base-path=/srv /srv",
        ]);
        let deadline = Instant::now() + Duration::from_secs(30);
        while !docker_answers(&["exec", &daemon.0, "git", "ls-remote", &daemon.url()]) {
            assert!(
                Instant::now() < deadline,
                "git daemon never served: {}",
                String::from_utf8_lossy(&docker(&["logs", &daemon.0]).stderr)
            );
            std::thread::sleep(Duration::from_millis(200));
        }
        daemon
    }

    fn url(&self) -> String {
        format!("git://{}/repo.git", self.0)
    }
}

impl Drop for GitDaemon {
    fn drop(&mut self) {
        docker(&["rm", "--force", &self.0]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repository_is_cloned_at_the_first_start() {
    let Some(lab) = Lab::open("repository") else {
        return;
    };
    let engine = lab.engine(10).await;
    let daemon = GitDaemon::serve(&lab);
    let id = lab.create(&engine, "main").await;
    let url = daemon.url();
    let sandbox_file = format!(
        r#"{{"api": "http://corral.invalid", "web": "http://corral.invalid", "sandbox": "main",
            "token": "corral_sbx_test", "repository": {{"url": "{url}", "branch": "main"}}}}"#
    );
    let boot = Boot {
        env: VariableMap::new(),
        files: home_files(&[(".config/corral/sandbox.json", 0o600, &sandbox_file)]),
    };
    assert!(wake_with(&engine, &id, boot).await);
    assert_eq!(
        lab.ssh(
            &id,
            "git -C ~/repo branch --show-current; cat ~/repo/README ~/.config/corral/notices"
        )
        .await,
        format!("main\nhello\nCloned {url} into ~/repo")
    );
}

/// Image tags a test makes, removed when it drops. Declared before the lab, it drops after the
/// containers that use them.
#[derive(Default)]
struct Tags(Mutex<Vec<String>>);

impl Tags {
    fn named(test: &str, suffix: &str) -> String {
        format!("corral-test-docker-{test}-{}:{suffix}", std::process::id())
    }

    /// Points `tag` at the image `reference` names.
    fn tag(&self, reference: &str, tag: &str) {
        docker_ok(&["tag", reference, tag]);
        let mut tags = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !tags.iter().any(|known| known == tag) {
            tags.push(tag.to_owned());
        }
    }

    /// The sandbox image under a new ID, tagged `tag`; returns that ID.
    fn variant(&self, tag: &str) -> String {
        self.variant_of(&image(), tag)
    }

    /// The image `reference` names under a new ID, tagged `tag`; returns that ID.
    fn variant_of(&self, reference: &str, tag: &str) -> String {
        // The overlay has no command of its own, and a create needs one, never run.
        let source = docker_ok(&["create", reference, "/bin/true"]);
        docker_ok(&[
            "commit",
            "--change",
            "LABEL corral.test=variant",
            &source,
            tag,
        ]);
        docker_ok(&["rm", &source]);
        self.tag(tag, tag);
        image_id(tag)
    }
}

impl Drop for Tags {
    fn drop(&mut self) {
        for tag in self.0.get_mut().unwrap_or_else(PoisonError::into_inner) {
            docker(&["rmi", tag]);
        }
    }
}

fn image_id(reference: &str) -> String {
    docker_ok(&["image", "inspect", "--format", "{{.Id}}", reference])
}

fn inspect(container: &str, format: &str) -> String {
    docker_ok(&["inspect", "--format", format, container])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_from_stopped_remakes_an_outdated_container_keeping_its_home() {
    let tags = Tags::default();
    let Some(lab) = Lab::open("converge") else {
        return;
    };
    let engine = lab.engine(10).await;
    let (current, newer) = (
        Tags::named("converge", "current"),
        Tags::named("converge", "newer"),
    );
    tags.tag(&image(), &current);
    let newer_id = tags.variant(&newer);
    let spec = SandboxSpec {
        image: current.clone(),
        ..spec("main")
    };
    let id = lab.create_from(&engine, &spec).await;
    let name = container_name(&id);
    wake(&engine, &id, VariableMap::new()).await;
    lab.ssh(&id, "echo kept > ~/kept").await;
    engine.stop(&id).await.unwrap();

    // What an engine from before this one made: no definition label, and an env var it dropped.
    let labels: BTreeMap<String, String> =
        serde_json::from_str(&inspect(&name, "{{json .Config.Labels}}")).unwrap();
    let volume = format!(
        "type=volume,source=corral-home-{},target=/home/sandbox",
        id.0
    );
    let mut old = vec![
        "create".to_owned(),
        format!("--name={name}"),
        format!("--network={}", lab.network),
        format!("--mount={volume}"),
        "--env=CORRAL_SSHD=1".to_owned(),
        "--env=CORRAL_RETIRED=1".to_owned(),
        "--cpus=1".to_owned(),
        "--memory=1g".to_owned(),
    ];
    old.extend(
        labels
            .iter()
            .filter(|(key, _)| key.as_str() != "corral.adamaq01.fr/definition")
            .map(|(key, value)| format!("--label={key}={value}")),
    );
    old.push(current.clone());
    docker_ok(&["rm", &name]);
    docker_ok(&old.iter().map(String::as_str).collect::<Vec<_>>());

    let booted = wake_with(&engine, &id, Boot::default()).await;
    assert!(booted);
    assert_eq!(lab.ssh(&id, "cat ~/kept").await, "kept");
    let env = inspect(&name, "{{json .Config.Env}}");
    assert!(!env.contains("CORRAL_RETIRED"), "{env}");
    let remade = inspect(&name, "{{.Id}}");

    tags.tag(&newer, &current);
    let booted = wake_with(&engine, &id, Boot::default()).await;
    assert!(!booted);
    assert_eq!(
        inspect(&name, "{{.Id}}"),
        remade,
        "a running sandbox is left as it is"
    );

    engine.stop(&id).await.unwrap();
    wake(&engine, &id, VariableMap::new()).await;
    assert_eq!(
        inspect(&name, "{{.Image}}"),
        newer_id,
        "the next start takes the image its reference names now"
    );
    assert_eq!(lab.ssh(&id, "cat ~/kept").await, "kept");
    let remade = inspect(&name, "{{.Id}}");

    engine.stop(&id).await.unwrap();
    wake(&engine, &id, VariableMap::new()).await;
    assert_eq!(
        inspect(&name, "{{.Id}}"),
        remade,
        "a container that is up to date is kept"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_from_stopped_remakes_the_sandbox_from_the_spec_it_is_given() {
    let tags = Tags::default();
    let Some(lab) = Lab::open("respec") else {
        return;
    };
    let engine = lab.engine(10).await;
    let newer = Tags::named("respec", "newer");
    let newer_id = tags.variant(&newer);
    let id = lab.create(&engine, "main").await;
    let name = container_name(&id);
    wake(&engine, &id, VariableMap::new()).await;
    lab.ssh(&id, "echo kept > ~/kept").await;

    let mut edited = spec("main");
    edited.image.clone_from(&newer);
    edited.resources.memory_bytes = Allocation::new(256 << 20, 2 << 30).unwrap();
    let running = engine
        .start(&id, Some(&edited), Boot::default(), WAKE)
        .await
        .unwrap();
    assert!(!running.booted, "a running sandbox is left as it is");
    assert_eq!(inspect(&name, "{{.Config.Image}}"), image());

    engine.stop(&id).await.unwrap();
    let started = engine
        .start(&id, Some(&edited), Boot::default(), WAKE)
        .await
        .unwrap();
    assert!(started.booted);
    assert_eq!(started.readiness, Readiness::Ready);
    assert_eq!(
        (
            inspect(&name, "{{.Image}}"),
            inspect(&name, "{{.HostConfig.Memory}}")
        ),
        (newer_id, (2u64 << 30).to_string())
    );
    assert_eq!(lab.ssh(&id, "cat ~/kept").await, "kept");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_from_stopped_mounts_the_overlay_the_engine_pinned() {
    let tags = Tags::default();
    let Some(lab) = Lab::open("overlay") else {
        return;
    };
    let newer = Tags::named("overlay", "newer");
    let newer_id = tags.variant_of(&overlay(), &newer);
    let overlay_id = image_id(&overlay());
    let engine = lab.engine(10).await;
    let id = lab.create(&engine, "main").await;
    let name = container_name(&id);
    wake(&engine, &id, VariableMap::new()).await;
    lab.ssh(&id, "echo kept > ~/kept").await;
    let first = inspect(&name, "{{.Id}}");
    let mounts = inspect(&name, "{{json .HostConfig.Mounts}}");
    assert!(mounts.contains(&overlay_id), "{mounts}");

    let upgraded = lab.engine_with(10, &newer).await;
    wake(&upgraded, &id, VariableMap::new()).await;
    assert_eq!(
        inspect(&name, "{{.Id}}"),
        first,
        "a running sandbox keeps its overlay"
    );
    upgraded.stop(&id).await.unwrap();
    wake(&upgraded, &id, VariableMap::new()).await;
    let mounts = inspect(&name, "{{json .HostConfig.Mounts}}");
    assert!(mounts.contains(&newer_id), "{mounts}");
    assert_ne!(inspect(&name, "{{.Id}}"), first);
    assert_eq!(lab.ssh(&id, "cat ~/kept").await, "kept");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remake_cut_short_finishes_at_the_next_start() {
    let tags = Tags::default();
    let Some(lab) = Lab::open("remake") else {
        return;
    };
    let engine = lab.engine(10).await;
    let (current, newer) = (
        Tags::named("remake", "current"),
        Tags::named("remake", "newer"),
    );
    tags.tag(&image(), &current);
    let newer_id = tags.variant(&newer);
    let spec = SandboxSpec {
        image: current.clone(),
        ..spec("main")
    };
    let id = lab.create_from(&engine, &spec).await;
    let name = container_name(&id);
    let replacement = format!("{name}-next");
    wake(&engine, &id, VariableMap::new()).await;
    lab.ssh(&id, "echo kept > ~/kept").await;
    engine.stop(&id).await.unwrap();

    // Cut short before the old container went: its replacement is left over.
    tags.tag(&newer, &current);
    docker_ok(&["create", "--name", &replacement, &image()]);
    wake(&engine, &id, VariableMap::new()).await;
    assert_eq!(inspect(&name, "{{.Image}}"), newer_id);
    assert!(!exists("container", &replacement));
    assert_eq!(lab.ssh(&id, "cat ~/kept").await, "kept");

    // Cut short after: the complete replacement is all there is.
    engine.stop(&id).await.unwrap();
    docker_ok(&["rename", &name, &replacement]);
    wake(&engine, &id, VariableMap::new()).await;
    assert!(!exists("container", &replacement));
    assert_eq!(lab.ssh(&id, "cat ~/kept").await, "kept");

    engine.stop(&id).await.unwrap();
    docker_ok(&["create", "--name", &replacement, &image()]);
    engine.delete(&id).await.unwrap();
    assert!(!exists("container", &name));
    assert!(!exists("container", &replacement));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_into_a_sandbox_ends_when_the_sandbox_is_remade() {
    let Some(lab) = Lab::open("streamend") else {
        return;
    };
    let engine = lab.engine(10).await;
    let id = lab.create(&engine, "main").await;
    let name = container_name(&id);
    wake(&engine, &id, VariableMap::new()).await;
    let made = inspect(&name, "{{.Id}}");
    let argv = ["/opt/corral/libexec/corral-sshd", lab.public_key.as_str()];
    let mut stream = lab.streams.open(&id, &argv).await.unwrap().compat();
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
    engine.stop(&id).await.unwrap();
    let mut larger = spec("main");
    larger.resources.memory_bytes = Allocation::new(256 << 20, 2 << 30).unwrap();
    engine
        .start(&id, Some(&larger), Boot::default(), WAKE)
        .await
        .unwrap();
    assert_ne!(inspect(&name, "{{.Id}}"), made, "the container was remade");
    let (ended, how) = tokio::time::timeout(Duration::from_mins(1), reading)
        .await
        .expect("the stream was still open a minute after the restart")
        .unwrap();
    let after = ended.duration_since(restarted);
    eprintln!("the stream ended {after:?} after the restart began: {how:?}");
    assert!(after <= Duration::from_secs(15), "it ended {after:?} after");
}

// On one thread, so that the log captures the engine's work.
#[tokio::test]
async fn operations_log_at_debug_and_failures_at_warn() {
    let Some(lab) = Lab::open("logs") else {
        return;
    };
    let engine = lab.engine(1).await;
    let logs = Logs::capture();
    let id = lab.create(&engine, "box").await;
    engine
        .start(&id, None, Boot::default(), Duration::from_secs(30))
        .await
        .unwrap();
    engine.stop(&id).await.unwrap();
    engine.delete(&id).await.unwrap();
    let mut starved = spec("starved");
    starved.resources.memory_bytes = Allocation::new(1 << 20, 1 << 20).unwrap();
    let starved_id = SandboxId::generate(&starved.owner, &starved.name);
    let refused = engine.create(&starved_id, &starved).await;
    engine.delete(&starved_id).await.unwrap();
    assert!(
        matches!(refused, Err(Error::Internal { .. })),
        "{refused:?}"
    );

    let done: Vec<_> = logs
        .of("a Docker operation succeeded")
        .into_iter()
        .map(|line| {
            assert!(line.starts_with("DEBUG"), "{line}");
            line.split("succeeded ").nth(1).unwrap().to_owned()
        })
        .collect();
    let starved_id = &starved_id.0;
    assert_eq!(
        done,
        [
            format!("operation=create sandbox={}", id.0),
            format!("operation=start sandbox={}", id.0),
            format!("operation=stop sandbox={}", id.0),
            format!("operation=delete sandbox={}", id.0),
            format!("operation=delete sandbox={starved_id}"),
        ]
    );
    let failed = logs.one("a Docker operation failed");
    assert!(failed.starts_with(" WARN"), "{failed}");
    let shown = format!("failed operation=create sandbox={starved_id} reason=\"create corral-");
    assert!(failed.contains(&shown), "{failed}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_starts_never_exceed_max_running() {
    const MAX: usize = 2;
    let Some(lab) = Lab::open("capacity") else {
        return;
    };
    let engine = lab.engine(MAX).await;
    let mut ids = Vec::new();
    for n in 0..2 * MAX {
        ids.push(lab.create(&engine, &format!("box-{n}")).await);
    }

    let mut starts = JoinSet::new();
    for id in ids.clone() {
        let engine = engine.clone();
        starts.spawn(async move {
            engine
                .start(&id, None, Boot::default(), Duration::ZERO)
                .await
        });
    }
    let (mut started, mut refused) = (0, 0);
    while let Some(outcome) = starts.join_next().await {
        match outcome.unwrap() {
            Ok(_) => started += 1,
            Err(Error::LimitReached(_)) => refused += 1,
            Err(other) => panic!("{other:?}"),
        }
    }
    assert_eq!((started, refused), (MAX, MAX));
    let mut running = Vec::new();
    for id in &ids {
        if state(&engine, id).await == SandboxStatus::Running {
            running.push(id.clone());
        }
    }
    assert_eq!(running.len(), MAX);

    let asleep = ids.iter().find(|id| !running.contains(id)).unwrap();
    assert!(matches!(
        engine
            .start(asleep, None, Boot::default(), Duration::ZERO)
            .await,
        Err(Error::LimitReached(_))
    ));
    engine.stop(&running[0]).await.unwrap();
    engine
        .start(asleep, None, Boot::default(), Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(state(&engine, asleep).await, SandboxStatus::Running);
}

#[tokio::test]
async fn connect_makes_a_missing_network() {
    if !docker_answers(&["image", "inspect", &overlay()]) {
        assert!(std::env::var_os("CI").is_none(), "CI needs a Docker daemon");
        eprintln!(
            "skipped: no Docker daemon or image {} (tests/images.sh builds it)",
            overlay()
        );
        return;
    }
    let missing = format!("corral-test-docker-missing-{}", std::process::id());
    let connected = DockerEngine::connect(
        DockerConfig {
            network: missing.clone(),
            overlay_image: overlay(),
            host_address: HOST,
            ..DockerConfig::default()
        },
        Arc::new(Fixed(1)),
        Arc::new(FakeRegistry::default()),
    )
    .await;
    let made = docker_ok(&[
        "network",
        "inspect",
        "--format",
        "{{index .Labels \"app.kubernetes.io/managed-by\"}} \
         {{index .Labels \"corral.adamaq01.fr/pinned-subnet\"}} {{len .IPAM.Config}}",
        &missing,
    ]);
    let probe = docker_ok(&[
        "network",
        "ls",
        "--quiet",
        "--filter",
        &format!("name={missing}-subnet"),
    ]);
    docker(&["network", "rm", &missing]);
    assert!(connected.is_ok(), "{:?}", connected.err());
    assert_eq!(
        made, "corral true 1",
        "made with a subnet of its own, pinned"
    );
    assert_eq!(probe, "", "the network that found the subnet is gone");
}

#[tokio::test]
async fn connect_makes_the_network_with_the_configured_subnet() {
    if !docker_answers(&["image", "inspect", &overlay()]) {
        assert!(std::env::var_os("CI").is_none(), "CI needs a Docker daemon");
        eprintln!(
            "skipped: no Docker daemon or image {} (tests/images.sh builds it)",
            overlay()
        );
        return;
    }
    let configured = format!("corral-test-docker-subnet-{}", std::process::id());
    let connected = DockerEngine::connect(
        DockerConfig {
            network: configured.clone(),
            subnet: Some("10.213.7.0/24".parse().unwrap()),
            overlay_image: overlay(),
            host_address: HOST,
            ..DockerConfig::default()
        },
        Arc::new(Fixed(1)),
        Arc::new(FakeRegistry::default()),
    )
    .await;
    let made = docker_ok(&[
        "network",
        "inspect",
        "--format",
        "{{(index .IPAM.Config 0).Subnet}} {{index .Labels \"corral.adamaq01.fr/pinned-subnet\"}}",
        &configured,
    ]);
    docker(&["network", "rm", &configured]);
    assert!(connected.is_ok(), "{:?}", connected.err());
    assert_eq!(made, "10.213.7.0/24 true");
}

#[tokio::test]
async fn a_network_made_before_pinned_addresses_gives_unpinned_containers_and_no_private_address() {
    let Some(lab) = Lab::open("unpinned") else {
        return;
    };
    docker_ok(&[
        "network",
        "create",
        "--label",
        "app.kubernetes.io/managed-by=corral",
        &lab.network,
    ]);
    let logs = Logs::capture();
    let engine = lab.engine(10).await;
    let before = format!(
        "the Docker network {} was made before pinned addresses; remove it while no sandbox \
         exists, and Corral makes it again",
        lab.network
    );
    let warned = logs.one(&before);
    assert!(warned.starts_with(" WARN"), "{warned}");
    let id = lab.create(&engine, "main").await;
    let name = container_name(&id);
    wake(&engine, &id, VariableMap::new()).await;
    assert_eq!(state(&engine, &id).await, SandboxStatus::Running);
    assert_eq!(
        inspect(
            &name,
            &format!(
                "{{{{json (index .NetworkSettings.Networks \"{}\").IPAMConfig}}}} \
                 [{{{{index .Config.Labels \"corral.adamaq01.fr/private-address\"}}}}]",
                lab.network
            )
        ),
        "null []",
        "the container is not pinned"
    );
    let db = Port::parse("5432/tcp").unwrap();
    assert!(matches!(
        engine.private_address(&id, &[db]).await,
        Err(Error::Invalid(message)) if message == before
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inspection_shows_the_container_its_image_home_and_events() {
    let Some(lab) = Lab::open("inspection") else {
        return;
    };
    let engine = lab.engine(10).await;
    let id = lab.create(&engine, "main").await;
    let name = container_name(&id);
    let volume = format!("corral-home-{}", id.0);
    let image_id = docker_ok(&["image", "inspect", "--format", "{{.Id}}", &image()]);
    let container_id = docker_ok(&["inspect", "--format", "{{.Id}}", &name]);

    let created = engine.inspect(&id).await.unwrap();
    for (label, value) in [
        ("Container", Some(name.as_str())),
        ("Container ID", Some(&container_id)),
        ("State", Some("created")),
        ("Started", None),
        ("Exit code", None),
        ("Network", Some(&lab.network)),
        ("Image", Some(&image())),
        ("Image ID", Some(&image_id)),
        ("Home volume", Some(&volume)),
        ("Volume driver", Some("local")),
    ] {
        assert_eq!(fact(&created, label), value, "{label}: {created:#?}");
    }

    wake(&engine, &id, VariableMap::new()).await;
    let running = engine.inspect(&id).await.unwrap();
    assert_eq!(fact(&running, "State"), Some("running"));
    assert!(fact(&running, "Started").is_some_and(|at| at.ends_with(" UTC")));
    assert_eq!(fact(&running, "Finished"), None);

    engine.stop(&id).await.unwrap();
    let stopped = engine.inspect(&id).await.unwrap();
    assert_eq!(fact(&stopped, "State"), Some("exited"));
    assert!(fact(&stopped, "Exit code").is_some(), "{stopped:#?}");
    assert!(fact(&stopped, "Finished").is_some(), "{stopped:#?}");
    let events: Vec<(&str, EventKind)> = stopped
        .events
        .iter()
        .map(|event| (event.reason.as_str(), event.kind))
        .collect();
    let started = events
        .iter()
        .position(|event| *event == ("Started", EventKind::Normal));
    let exited = events
        .iter()
        .position(|event| *event == ("Exited", EventKind::Normal));
    assert!(
        matches!((exited, started), (Some(exited), Some(started)) if exited < started),
        "a stop's exit is normal and newer than the start: {events:?}"
    );
    let object = format!("Container {name}");
    assert!(stopped.events.iter().all(|event| event.object == object));

    engine.delete(&id).await.unwrap();
    let gone = engine.inspect(&id).await.unwrap();
    assert!(
        gone.facts.iter().all(|fact| fact.value.is_none()),
        "{gone:#?}"
    );
}

fn fact<'a>(inspection: &'a Inspection, label: &str) -> Option<&'a str> {
    inspection
        .facts
        .iter()
        .find(|fact| fact.label == label)
        .and_then(|fact| fact.value.as_deref())
}

/// A port no one on the host listens on now, which the system picked.
fn free_port(protocol: Protocol) -> Port {
    let number = match protocol {
        Protocol::Tcp => std::net::TcpListener::bind((HOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port(),
        Protocol::Udp => UdpSocket::bind((HOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port(),
    };
    Port::new(number, protocol).unwrap()
}

fn asking(spec: SandboxSpec, ports: &[Port]) -> SandboxSpec {
    SandboxSpec {
        reach: Some(ReachRequest::new(ports.to_vec()).unwrap()),
        ..spec
    }
}

fn owned_by(handle: &str, name: &str) -> SandboxSpec {
    SandboxSpec {
        owner: Handle::parse(handle).unwrap(),
        ..spec(name)
    }
}

/// Each port the container publishes, with the host address and port it is published on.
fn published(container: &str) -> BTreeMap<String, Vec<String>> {
    let bindings: BTreeMap<String, Option<Vec<BTreeMap<String, String>>>> =
        serde_json::from_str(&inspect(container, "{{json .HostConfig.PortBindings}}")).unwrap();
    bindings
        .into_iter()
        .map(|(port, bindings)| {
            let at = bindings
                .unwrap_or_default()
                .iter()
                .map(|binding| format!("{}:{}", binding["HostIp"], binding["HostPort"]))
                .collect();
            (port, at)
        })
        .collect()
}

fn published_at(ports: &[Port]) -> BTreeMap<String, Vec<String>> {
    ports
        .iter()
        .map(|port| (port.to_string(), vec![format!("{HOST}:{}", port.number())]))
        .collect()
}

/// The reach in force, its ports in order.
async fn reach(engine: &DockerEngine, id: &SandboxId) -> Option<Reached> {
    let mut reached = engine.reach(id).await.unwrap()?;
    reached.ports.sort_unstable();
    Some(reached)
}

fn reached_at_host(ports: &[Port]) -> Reached {
    let mut ports = ports.to_vec();
    ports.sort_unstable();
    Reached {
        address: Some(HOST),
        ports,
    }
}

async fn start_from(engine: &DockerEngine, id: &SandboxId, spec: &SandboxSpec) -> Result<bool> {
    let started = engine.start(id, Some(spec), Boot::default(), WAKE).await?;
    assert_eq!(started.readiness, Readiness::Ready, "{}", id.0);
    Ok(started.booted)
}

fn taken(result: Result<impl std::fmt::Debug>) -> String {
    match result {
        Err(Error::Conflict(message)) => message,
        other => panic!("{other:?}"),
    }
}

/// What a listener on `port` in the sandbox answers on the host's address.
async fn answer_on_the_host(port: Port) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let mut answer = String::new();
        if let Ok(mut stream) = TcpStream::connect((HOST, port.number())) {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let _ = stream.read_to_string(&mut answer);
        }
        if !answer.is_empty() || Instant::now() > deadline {
            return answer;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reach_publishes_each_port_on_the_host_address_and_reads_them_back() {
    let Some(lab) = Lab::open("reach") else {
        return;
    };
    let engine = lab.engine(10).await;
    let plain = lab.create(&engine, "plain").await;
    wake(&engine, &plain, VariableMap::new()).await;
    assert_eq!(
        published(&container_name(&plain)),
        BTreeMap::new(),
        "a sandbox without reach publishes nothing"
    );
    assert_eq!(reach(&engine, &plain).await, None);

    let ports = [free_port(Protocol::Tcp), free_port(Protocol::Udp)];
    let id = lab.create_from(&engine, &asking(spec("web"), &ports)).await;
    let name = container_name(&id);
    wake(&engine, &id, VariableMap::new()).await;
    assert_eq!(published(&name), published_at(&ports));
    assert_eq!(reach(&engine, &id).await, Some(reached_at_host(&ports)));

    let listener = format!(
        "import socket\n\
         server = socket.create_server(('', {}))\n\
         while True:\n    \
             client, _ = server.accept()\n    \
             client.sendall(b'reached\\n')\n    \
             client.close()",
        ports[0].number()
    );
    docker_ok(&["exec", "--detach", &name, "python3", "-c", &listener]);
    assert_eq!(answer_on_the_host(ports[0]).await, "reached\n");

    engine.stop(&id).await.unwrap();
    assert_eq!(
        reach(&engine, &id).await,
        Some(reached_at_host(&ports)),
        "asleep, it keeps its address"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_port_another_sandbox_holds_is_refused_naming_it() {
    let Some(lab) = Lab::open("taken") else {
        return;
    };
    let engine = lab.engine(10).await;
    let port = free_port(Protocol::Tcp);
    let alices = asking(owned_by("alice", "main"), &[port]);
    let holder = lab.create_from(&engine, &alices).await;
    wake(&engine, &holder, VariableMap::new()).await;
    engine.stop(&holder).await.unwrap();
    let refusal = format!("port {port} is taken by sandbox main.alice");

    let bobs = asking(owned_by("bob", "dev"), &[free_port(Protocol::Udp), port]);
    let (refused, created) = lab.try_create(&engine, &bobs).await;
    assert_eq!(taken(created), refusal, "asleep, alice's sandbox holds it");
    assert!(!exists("container", &container_name(&refused)));
    assert!(!exists("volume", &format!("corral-home-{}", refused.0)));

    let dev = lab.create_from(&engine, &owned_by("bob", "dev")).await;
    assert_eq!(taken(start_from(&engine, &dev, &bobs).await), refusal);
    assert_eq!(state(&engine, &dev).await, SandboxStatus::Sleeping);
    assert_eq!(reach(&engine, &dev).await, None);

    let other_protocol = Port::new(port.number(), Protocol::Udp).unwrap();
    let udp = asking(owned_by("bob", "dev"), &[other_protocol]);
    assert!(start_from(&engine, &dev, &udp).await.unwrap());
    assert_eq!(
        reach(&engine, &dev).await,
        Some(reached_at_host(&[other_protocol]))
    );

    assert!(
        start_from(&engine, &holder, &owned_by("alice", "main"))
            .await
            .unwrap()
    );
    assert_eq!(reach(&engine, &holder).await, None);
    engine.stop(&dev).await.unwrap();
    let both = asking(owned_by("bob", "dev"), &[port, other_protocol]);
    assert!(start_from(&engine, &dev, &both).await.unwrap());
    assert_eq!(
        reach(&engine, &dev).await,
        Some(reached_at_host(&[port, other_protocol])),
        "the port is free once its holder's next start removed its reach"
    );
}

/// Corral's answer to the connector, served in the sandbox on 127.0.0.1:8080, which writes each
/// request's path and token to /tmp/asked.
const FAKE_CORRAL: &str = r#"
import http.server

class Corral(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        with open("/tmp/asked", "a") as asked:
            asked.write(f"{self.path} {self.headers['Authorization']}\n")
        body = b'{"token": null, "privateAddress": null, "ingressVersion": 0}'
        self.send_response(200)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

http.server.HTTPServer(("127.0.0.1", 8080), Corral).serve_forever()
"#;

/// The sandbox's own token file, which points the connector at Corral on the sandbox's port 8080.
const SANDBOX_TOKEN_FILE: &str = r#"{"api": "http://127.0.0.1:8080", "web": "http://corral.invalid",
        "sandbox": "main", "token": "corral_sbx_connector", "repository": null}"#;

fn connector_boot() -> Boot {
    Boot {
        env: VariableMap::new(),
        files: home_files(&[(".config/corral/sandbox.json", 0o600, SANDBOX_TOKEN_FILE)]),
    }
}

/// What `command` prints in the container, waiting up to 40 seconds for it to be `expected`,
/// since the connector asks again every 15 seconds while it has no tunnel.
async fn eventually(container: &str, command: &str, expected: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let printed = docker(&["exec", container, "/opt/corral/bin/sh", "-c", command]);
        let printed = String::from_utf8_lossy(&printed.stdout)
            .trim_end()
            .to_owned();
        if printed == expected || Instant::now() > deadline {
            return printed;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandbox_whose_spec_has_a_connector_gets_one_beside_it() {
    let Some(lab) = Lab::open("connector") else {
        return;
    };
    let engine = lab.engine(10).await;
    let connected = SandboxSpec {
        connector: true,
        ..spec("main")
    };
    let id = lab.create_from(&engine, &connected).await;
    let name = container_name(&id);
    let connector = format!("{name}-connector");
    let started = engine
        .start(&id, Some(&connected), connector_boot(), WAKE)
        .await
        .unwrap();
    assert!(started.booted && started.readiness == Readiness::Ready);
    lab.ssh(&id, "echo kept > ~/kept").await;

    assert_eq!(inspect(&connector, "{{.State.Running}}"), "true");
    assert_eq!(
        inspect(&connector, "{{.HostConfig.NetworkMode}}"),
        format!("container:{}", inspect(&name, "{{.Id}}")),
        "it is in the sandbox's network namespace"
    );
    assert_eq!(inspect(&connector, "{{.Image}}"), image_id(&overlay()));
    assert_eq!(
        inspect(&connector, "{{json .Config.Entrypoint}} {{.Config.User}}"),
        r#"["/bin/tini","--","/bin/corral","connector"] 0:0"#
    );
    assert_eq!(
        inspect(
            &connector,
            "{{json .HostConfig.CapAdd}} {{json .HostConfig.CapDrop}}"
        ),
        r#"null ["ALL"]"#,
        "the connector has no capability"
    );
    assert_eq!(
        inspect(
            &connector,
            "{{.HostConfig.CpuShares}} {{.HostConfig.MemoryReservation}} {{.HostConfig.Memory}}"
        ),
        format!("51 {} {}", 64 << 20, 256 << 20),
        "50m of CPU and 64Mi requested, at most 256Mi"
    );
    assert_eq!(
        inspect(&name, "{{.HostConfig.NanoCpus}} {{.HostConfig.Memory}}"),
        format!("1000000000 {}", 1u64 << 30),
        "the sandbox keeps its own size"
    );
    assert_eq!(
        docker_ok(&[
            "exec",
            &connector,
            "/bin/busybox",
            "cat",
            "/etc/corral/sandbox.json"
        ]),
        SANDBOX_TOKEN_FILE
    );

    docker_ok(&["exec", "--detach", &name, "python3", "-c", FAKE_CORRAL]);
    let asked = "/api/sandbox/connector Bearer corral_sbx_connector";
    assert_eq!(
        eventually(&name, "head -n 1 /tmp/asked", asked).await,
        asked,
        "the connector asks Corral with the sandbox's own token, over the sandbox's network"
    );

    engine.stop(&id).await.unwrap();
    assert!(start_from(&engine, &id, &spec("main")).await.unwrap());
    assert!(
        !exists("container", &connector),
        "the next start from stopped without one removes it"
    );
    assert_eq!(lab.ssh(&id, "cat ~/kept").await, "kept");
}

/// The network namespace the container's processes run in.
fn network_namespace(container: &str, busybox: &str) -> String {
    docker_ok(&["exec", container, busybox, "readlink", "/proc/self/ns/net"])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_connector_sleeps_and_wakes_with_its_sandbox_and_goes_with_it() {
    let Some(lab) = Lab::open("connector-sleep") else {
        return;
    };
    let engine = lab.engine(10).await;
    let connected = SandboxSpec {
        connector: true,
        ..spec("main")
    };
    let id = lab.create_from(&engine, &connected).await;
    let name = container_name(&id);
    let connector = format!("{name}-connector");
    let beside = || {
        assert_eq!(inspect(&connector, "{{.State.Running}}"), "true");
        assert_eq!(
            network_namespace(&connector, "/bin/busybox"),
            network_namespace(&name, "/opt/corral/bin/busybox"),
            "it runs in the sandbox's network namespace"
        );
    };
    let started = engine
        .start(&id, Some(&connected), connector_boot(), WAKE)
        .await
        .unwrap();
    assert!(started.booted && started.readiness == Readiness::Ready);
    beside();
    let made = inspect(&connector, "{{.Id}}");

    engine.stop(&id).await.unwrap();
    assert_eq!(state(&engine, &id).await, SandboxStatus::Sleeping);
    assert_eq!(
        inspect(&connector, "{{.State.Running}}"),
        "false",
        "it sleeps with its sandbox"
    );

    let woken = engine
        .start(&id, Some(&connected), connector_boot(), WAKE)
        .await
        .unwrap();
    assert!(woken.booted && woken.readiness == Readiness::Ready);
    beside();
    assert_eq!(
        inspect(&connector, "{{.Id}}"),
        made,
        "the same connector wakes with it"
    );

    engine.delete(&id).await.unwrap();
    assert!(!exists("container", &connector), "it goes with its sandbox");
    assert!(!exists("container", &name));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_published_ports_follow_a_changed_request_at_the_next_start() {
    let Some(lab) = Lab::open("reach-change") else {
        return;
    };
    let engine = lab.engine(10).await;
    let (first, second) = (free_port(Protocol::Tcp), free_port(Protocol::Tcp));
    let id = lab
        .create_from(&engine, &asking(spec("main"), &[first]))
        .await;
    let name = container_name(&id);
    wake(&engine, &id, VariableMap::new()).await;
    lab.ssh(&id, "echo kept > ~/kept").await;
    let made = inspect(&name, "{{.Id}}");

    engine.stop(&id).await.unwrap();
    wake(&engine, &id, VariableMap::new()).await;
    assert_eq!(
        inspect(&name, "{{.Id}}"),
        made,
        "a start without a spec keeps the container it reads back"
    );

    let changed = asking(spec("main"), &[second]);
    assert!(!start_from(&engine, &id, &changed).await.unwrap());
    assert_eq!(
        published(&name),
        published_at(&[first]),
        "a running sandbox is left as it is"
    );

    engine.stop(&id).await.unwrap();
    assert!(start_from(&engine, &id, &changed).await.unwrap());
    assert_eq!(published(&name), published_at(&[second]));
    assert_eq!(reach(&engine, &id).await, Some(reached_at_host(&[second])));
    assert_eq!(lab.ssh(&id, "cat ~/kept").await, "kept");

    engine.stop(&id).await.unwrap();
    assert!(start_from(&engine, &id, &spec("main")).await.unwrap());
    assert_eq!(published(&name), BTreeMap::new());
    assert_eq!(reach(&engine, &id).await, None);
    assert_eq!(lab.ssh(&id, "cat ~/kept").await, "kept");
}

/// Removes the container when it drops, even after a failed assertion.
struct Removed(String);

impl Drop for Removed {
    fn drop(&mut self) {
        docker(&["rm", "--force", &self.0]);
    }
}

/// The address the container has on the network now.
fn network_address(container: &str, network: &str) -> String {
    inspect(
        container,
        &format!("{{{{(index .NetworkSettings.Networks \"{network}\").IPAddress}}}}"),
    )
}

/// Starts a listener on port 5432 in the sandbox that answers `reached`, then connects to it at
/// `address` from the connector, as `cloudflared` does, until it answers or 30 seconds pass.
async fn connector_reaches(name: &str, address: Ipv4Addr) -> String {
    docker_ok(&[
        "exec",
        "--detach",
        name,
        "/opt/corral/bin/busybox",
        "nc",
        "-lk",
        "-p",
        "5432",
        "-e",
        "/opt/corral/bin/busybox",
        "echo",
        "reached",
    ]);
    let connector = format!("{name}-connector");
    let target = address.to_string();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let dialed = docker(&[
            "exec",
            &connector,
            "/bin/busybox",
            "nc",
            "-w",
            "5",
            &target,
            "5432",
        ]);
        let printed = String::from_utf8_lossy(&dialed.stdout)
            .trim_end()
            .to_owned();
        if printed == "reached" || Instant::now() > deadline {
            return printed;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandbox_keeps_its_private_address_across_a_remake_and_its_connector_reaches_it() {
    let Some(lab) = Lab::open("private") else {
        return;
    };
    let engine = lab.engine(10).await;
    let holder = Removed(format!("{}-holder", lab.network));
    docker_ok(&[
        "run",
        "--detach",
        "--name",
        &holder.0,
        "--network",
        &lab.network,
        "--entrypoint",
        "/bin/busybox",
        &overlay(),
        "sleep",
        "300",
    ]);
    let held: Ipv4Addr = network_address(&holder.0, &lab.network).parse().unwrap();
    let gateway = docker_ok(&[
        "network",
        "inspect",
        "--format",
        "{{(index .IPAM.Config 0).Gateway}}",
        &lab.network,
    ]);
    assert_eq!(
        gateway,
        Ipv4Addr::from(u32::from(held) - 1).to_string(),
        "Docker gave the holder the lowest address after the gateway"
    );
    let db = Port::parse("5432/tcp").unwrap();
    let connected = SandboxSpec {
        connector: true,
        ..spec("main")
    };
    let id = lab.create_from(&engine, &connected).await;
    let name = container_name(&id);
    let address = engine.private_address(&id, &[db]).await.unwrap();
    assert_eq!(
        address,
        Ipv4Addr::from(u32::from(held) + 1),
        "the lowest address free of the gateway and of what containers hold"
    );
    let dev = lab.create(&engine, "dev").await;
    let devs = Ipv4Addr::from(u32::from(address) + 1);
    assert_eq!(
        engine.private_address(&dev, &[db]).await.unwrap(),
        devs,
        "and of what Corral's containers are pinned to"
    );
    wake(&engine, &dev, VariableMap::new()).await;
    assert_eq!(
        network_address(&container_name(&dev), &lab.network),
        devs.to_string(),
        "a sandbox runs at its pin, not at the lowest address free when it starts"
    );

    let started = engine
        .start(&id, Some(&connected), connector_boot(), WAKE)
        .await
        .unwrap();
    assert!(started.booted && started.readiness == Readiness::Ready);
    assert_eq!(network_address(&name, &lab.network), address.to_string());
    assert_eq!(connector_reaches(&name, address).await, "reached");
    lab.ssh(&id, "echo kept > ~/kept").await;
    let made = inspect(&name, "{{.Id}}");

    engine.stop(&id).await.unwrap();
    let larger = SandboxSpec {
        resources: Resources {
            memory_bytes: Allocation::new(256 << 20, 2 << 30).unwrap(),
            ..connected.resources
        },
        ..connected.clone()
    };
    let woken = engine
        .start(&id, Some(&larger), connector_boot(), WAKE)
        .await
        .unwrap();
    assert!(woken.booted && woken.readiness == Readiness::Ready);
    assert_ne!(
        inspect(&name, "{{.Id}}"),
        made,
        "the start remade the container"
    );
    assert_eq!(lab.ssh(&id, "cat ~/kept").await, "kept");
    assert_eq!(engine.private_address(&id, &[db]).await.unwrap(), address);
    assert_eq!(network_address(&name, &lab.network), address.to_string());
    assert_eq!(
        connector_reaches(&name, address).await,
        "reached",
        "the remade sandbox answers its connector at the same address"
    );
}
