//! `corral connector`, run beside a sandbox in a container of its own that shares the sandbox's
//! network: it asks Corral for the sandbox's tunnel with the sandbox's own token, keeps
//! `cloudflared` running for it, and puts the sandbox's private address on `lo`.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::net::Ipv4Addr;
use std::os::fd::AsFd;
use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::client::{Client, Corral};
use crate::sandbox_file::SandboxFile;

/// Where the engine puts the sandbox's own token file in the connector's container.
pub const FILE: &str = "/etc/corral/sandbox.json";
const ASK: &str = "/api/sandbox/connector";
/// The longest a step waits, so that a `cloudflared` that ended is seen within it.
const WATCH: Duration = Duration::from_secs(1);

/// How often the connector asks Corral, and how long after `cloudflared` ended it runs it again.
pub struct Cadence {
    pub without_tunnel: Duration,
    pub with_tunnel: Duration,
    pub restart: Duration,
}

pub const CADENCE: Cadence = Cadence {
    without_tunnel: Duration::from_secs(15),
    with_tunnel: Duration::from_mins(1),
    restart: Duration::from_secs(5),
};

/// Runs until its container stops, unless the sandbox file at `file` cannot be read.
pub fn run(file: &Path, path: &OsStr) -> ExitCode {
    let file = match SandboxFile::read_at(file) {
        Ok(file) => file,
        Err(message) => {
            eprintln!("corral connector: {message}");
            return ExitCode::FAILURE;
        }
    };
    let corral = Client::new(&file);
    let mut connector = Connector::new(path, CADENCE);
    loop {
        let wait = connector.step(&corral, Instant::now());
        std::thread::sleep(wait);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Answer {
    token: Option<String>,
    private_address: Option<Ipv4Addr>,
    ingress_version: u64,
}

/// A tunnel as Corral names it, which `cloudflared` runs again for whenever either part changes.
#[derive(PartialEq, Eq)]
struct Tunnel {
    token: String,
    ingress_version: u64,
}

impl fmt::Debug for Tunnel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tunnel")
            .field("ingress_version", &self.ingress_version)
            .finish_non_exhaustive()
    }
}

/// `cloudflared` for a tunnel, which ends when this is dropped.
struct Supervised {
    tunnel: Tunnel,
    run: Run,
}

enum Run {
    Running(Child),
    /// Ended at that moment, to run again after the restart delay.
    Ended(Instant),
}

impl Drop for Supervised {
    fn drop(&mut self) {
        if let Run::Running(child) = &mut self.run {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct Connector {
    /// Where `cloudflared` and `busybox` are found.
    path: OsString,
    cadence: Cadence,
    next_ask: Option<Instant>,
    tunnel: Option<Supervised>,
    /// The private address it put on `lo`.
    address: Option<Ipv4Addr>,
}

impl Connector {
    fn new(path: &OsStr, cadence: Cadence) -> Self {
        Self {
            path: path.to_owned(),
            cadence,
            next_ask: None,
            tunnel: None,
            address: None,
        }
    }

    /// Asks Corral once it is due and follows the answer, keeping what runs while Corral cannot
    /// answer, runs `cloudflared` again once that is due, and says how long until the next step.
    fn step(&mut self, corral: &impl Corral, now: Instant) -> Duration {
        if self.next_ask.is_none_or(|at| at <= now) {
            match ask(corral) {
                Ok(answer) => self.follow(answer, now),
                Err(message) => eprintln!("corral connector: {message}"),
            }
            let every = if self.tunnel.is_some() {
                self.cadence.with_tunnel
            } else {
                self.cadence.without_tunnel
            };
            self.next_ask = Some(now + every);
        }
        self.supervise(now);
        [self.next_ask, self.restart_at()]
            .into_iter()
            .flatten()
            .map(|due| due.saturating_duration_since(now))
            .fold(WATCH, Duration::min)
    }

    fn follow(&mut self, answer: Answer, now: Instant) {
        if answer.private_address != self.address {
            if let Some(old) = self.address.take()
                && self.ip("del", old)
            {
                eprintln!("corral connector: took {old} off lo");
            }
            if let Some(new) = answer.private_address
                && self.ip("replace", new)
            {
                eprintln!("corral connector: {new} is on lo");
                self.address = Some(new);
            }
        }
        let wanted = answer.token.map(|token| Tunnel {
            token,
            ingress_version: answer.ingress_version,
        });
        if self.tunnel.as_ref().map(|running| &running.tunnel) == wanted.as_ref() {
            return;
        }
        if self.tunnel.take().is_some() {
            eprintln!("corral connector: the tunnel changed, so cloudflared ended");
        }
        self.tunnel = wanted.map(|tunnel| Supervised {
            run: spawn(&self.path, &tunnel, now, &self.cadence),
            tunnel,
        });
    }

    fn supervise(&mut self, now: Instant) {
        let Some(supervised) = &mut self.tunnel else {
            return;
        };
        match &mut supervised.run {
            Run::Running(child) => {
                let ended = match child.try_wait() {
                    Ok(None) => return,
                    Ok(Some(status)) => status.to_string(),
                    Err(error) => error.to_string(),
                };
                eprintln!(
                    "corral connector: cloudflared ended ({ended}); it runs again in {}s",
                    self.cadence.restart.as_secs()
                );
                supervised.run = Run::Ended(now);
            }
            Run::Ended(at) if *at + self.cadence.restart <= now => {
                supervised.run = spawn(&self.path, &supervised.tunnel, now, &self.cadence);
            }
            Run::Ended(_) => {}
        }
    }

    fn restart_at(&self) -> Option<Instant> {
        match self.tunnel.as_ref()?.run {
            Run::Ended(at) => Some(at + self.cadence.restart),
            Run::Running(_) => None,
        }
    }

    /// Runs busybox's `ip addr <verb> <address>/32 dev lo`, saying whether it did.
    fn ip(&self, verb: &str, address: Ipv4Addr) -> bool {
        let address = format!("{address}/32");
        let ran = Command::new("busybox")
            .args(["ip", "addr", verb, &address, "dev", "lo"])
            .env("PATH", &self.path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status();
        match ran {
            Ok(status) if status.success() => true,
            Ok(status) => {
                eprintln!("corral connector: ip addr {verb} {address} dev lo failed ({status})");
                false
            }
            Err(error) => {
                eprintln!("corral connector: cannot run busybox ({error})");
                false
            }
        }
    }
}

fn ask(corral: &impl Corral) -> Result<Answer, String> {
    let reply = corral.get(ASK)?;
    if reply.status != 200 {
        return Err(reply.error());
    }
    serde_json::from_value(reply.body)
        .map_err(|error| format!("Corral's answer is not valid: {error}"))
}

/// `cloudflared` for `tunnel`, its output on the connector's standard error. The token goes in
/// `TUNNEL_TOKEN`, since any process that sees `cloudflared` can read its command line.
fn spawn(path: &OsStr, tunnel: &Tunnel, now: Instant, cadence: &Cadence) -> Run {
    let output = std::io::stderr()
        .as_fd()
        .try_clone_to_owned()
        .map_or_else(|_| Stdio::inherit(), Stdio::from);
    let spawned = Command::new("cloudflared")
        .args(["tunnel", "--no-autoupdate", "run"])
        .env("PATH", path)
        .env("TUNNEL_TOKEN", &tunnel.token)
        .stdin(Stdio::null())
        .stdout(output)
        .spawn();
    match spawned {
        Ok(child) => {
            eprintln!(
                "corral connector: cloudflared runs, ingress version {}",
                tunnel.ingress_version
            );
            Run::Running(child)
        }
        Err(error) => {
            eprintln!(
                "corral connector: cannot run cloudflared ({error}); it runs again in {}s",
                cadence.restart.as_secs()
            );
            Run::Ended(now)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};

    use super::{CADENCE, Connector, Tunnel};
    use crate::client::{Corral, Reply};

    /// Answers each ask with what it holds now, counting the asks.
    struct Fake {
        answer: RefCell<Result<(u16, Value), String>>,
        asked: Cell<usize>,
    }

    impl Fake {
        fn answering(body: Value) -> Self {
            Self {
                answer: RefCell::new(Ok((200, body))),
                asked: Cell::new(0),
            }
        }

        fn answer(&self, body: Value) {
            *self.answer.borrow_mut() = Ok((200, body));
        }

        fn refuse(&self, status: u16, body: Value) {
            *self.answer.borrow_mut() = Ok((status, body));
        }

        fn unreachable(&self) {
            *self.answer.borrow_mut() =
                Err("cannot reach Corral at http://corral:8080: connection refused".to_owned());
        }
    }

    impl Corral for Fake {
        fn get(&self, path: &str) -> Result<Reply, String> {
            assert_eq!(path, "/api/sandbox/connector");
            self.asked.set(self.asked.get() + 1);
            let (status, body) = self.answer.borrow().clone()?;
            Ok(Reply { status, body })
        }

        fn post(&self, path: &str, _: &Value) -> Result<Reply, String> {
            panic!("the connector never posts, here to {path}");
        }

        fn delete(&self, path: &str) -> Result<Reply, String> {
            panic!("the connector never deletes, here {path}");
        }
    }

    /// Records its pid, its `TUNNEL_TOKEN` and its arguments in `cloudflared.runs` beside the link
    /// it was run by, then runs until it is killed, or for 0.3 seconds when `crash` is there.
    const FAKE_CLOUDFLARED: &str = r#"#!/bin/sh
PATH=/usr/bin:/bin
dir=${0%/*}
echo "$$ TUNNEL_TOKEN=$TUNNEL_TOKEN $*" >>"$dir/cloudflared.runs"
[ -e "$dir/crash" ] && exec sleep 0.3
exec sleep 300
"#;

    /// Records its arguments in `busybox.runs` beside the link it was run by.
    const FAKE_BUSYBOX: &str = r#"#!/bin/sh
echo "$*" >>"${0%/*}/busybox.runs"
"#;

    /// The fake programs, written once so no test runs one while it is open.
    fn programs() -> &'static Path {
        static DIR: OnceLock<PathBuf> = OnceLock::new();
        DIR.get_or_init(|| {
            use std::os::unix::fs::PermissionsExt;
            let dir = scratch("programs");
            for (name, script) in [("cloudflared", FAKE_CLOUDFLARED), ("busybox", FAKE_BUSYBOX)] {
                let program = dir.join(name);
                std::fs::write(&program, script).unwrap();
                std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            dir
        })
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "corral-cli-connector-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The PATH of one test: links to the fake programs, which record beside them.
    fn bin(test: &str) -> PathBuf {
        let dir = scratch(test);
        for name in ["cloudflared", "busybox"] {
            std::os::unix::fs::symlink(programs().join(name), dir.join(name)).unwrap();
        }
        dir
    }

    fn lines(bin: &Path, record: &str) -> Vec<String> {
        std::fs::read_to_string(bin.join(record))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn busybox(bin: &Path) -> Vec<String> {
        lines(bin, "busybox.runs")
    }

    /// The pid and arguments of each run of `cloudflared`, once there are `count`.
    fn cloudflared(bin: &Path, count: usize) -> Vec<(u32, String)> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let runs: Vec<(u32, String)> = lines(bin, "cloudflared.runs")
                .iter()
                .map(|line| {
                    let (pid, args) = line.split_once(' ').unwrap();
                    (pid.parse().unwrap(), args.to_owned())
                })
                .collect();
            if runs.len() >= count || Instant::now() > deadline {
                assert_eq!(runs.len(), count, "{runs:?}");
                return runs;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Whether the process runs, or ended without its parent having waited for it yet.
    fn alive(pid: u32) -> bool {
        Path::new(&format!("/proc/{pid}")).exists()
    }

    fn args(token: &str) -> String {
        format!("TUNNEL_TOKEN={token} tunnel --no-autoupdate run")
    }

    fn tunnel(token: &str, version: u64, address: Option<&str>) -> Value {
        json!({"token": token, "privateAddress": address, "ingressVersion": version})
    }

    fn no_tunnel() -> Value {
        json!({"token": null, "privateAddress": null, "ingressVersion": 2})
    }

    fn after(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    #[test]
    fn a_tunnel_runs_cloudflared_with_its_token_and_puts_the_address_on_lo() {
        let bin = bin("runs");
        let corral = Fake::answering(tunnel("token-one", 1, Some("100.64.0.7")));
        let mut connector = Connector::new(bin.as_os_str(), CADENCE);
        let start = Instant::now();
        let wait = connector.step(&corral, start);
        assert_eq!(corral.asked.get(), 1);
        assert_eq!(
            wait,
            Duration::from_secs(1),
            "it watches cloudflared every second"
        );
        let runs = cloudflared(&bin, 1);
        assert_eq!(runs[0].1, args("token-one"));
        assert!(alive(runs[0].0));
        assert_eq!(busybox(&bin), ["ip addr replace 100.64.0.7/32 dev lo"]);

        corral.answer(tunnel("token-one", 1, Some("100.64.0.9")));
        connector.step(&corral, after(start, 60_000));
        assert_eq!(
            busybox(&bin),
            [
                "ip addr replace 100.64.0.7/32 dev lo",
                "ip addr del 100.64.0.7/32 dev lo",
                "ip addr replace 100.64.0.9/32 dev lo",
            ]
        );
        assert_eq!(
            cloudflared(&bin, 1),
            runs,
            "the same tunnel keeps its cloudflared"
        );
        assert!(alive(runs[0].0));
        drop(connector);
        assert!(!alive(runs[0].0));
    }

    #[test]
    fn it_asks_every_15_seconds_without_a_tunnel_and_every_60_with_one() {
        let bin = bin("cadence");
        let corral = Fake::answering(no_tunnel());
        let mut connector = Connector::new(bin.as_os_str(), CADENCE);
        let start = Instant::now();
        connector.step(&corral, start);
        assert_eq!(
            connector.step(&corral, after(start, 14_600)),
            Duration::from_millis(400),
            "it wakes when the next ask is due"
        );
        for (at, asked) in [(14_999, 1), (15_000, 2), (29_999, 2)] {
            connector.step(&corral, after(start, at));
            assert_eq!(corral.asked.get(), asked, "at {at}ms");
        }
        corral.answer(tunnel("token-one", 1, None));
        connector.step(&corral, after(start, 30_000));
        assert_eq!(corral.asked.get(), 3);
        cloudflared(&bin, 1);
        for (at, asked) in [(89_999, 3), (90_000, 4)] {
            connector.step(&corral, after(start, at));
            assert_eq!(corral.asked.get(), asked, "at {at}ms");
        }
        assert_eq!(busybox(&bin), Vec::<String>::new());
    }

    #[test]
    fn a_changed_token_or_ingress_version_runs_cloudflared_again() {
        let bin = bin("changes");
        let corral = Fake::answering(tunnel("token-one", 1, None));
        let mut connector = Connector::new(bin.as_os_str(), CADENCE);
        let start = Instant::now();
        connector.step(&corral, start);
        let first = cloudflared(&bin, 1)[0].0;

        corral.answer(tunnel("token-one", 2, None));
        connector.step(&corral, after(start, 60_000));
        let runs = cloudflared(&bin, 2);
        assert!(!alive(first));
        assert_eq!(runs[1].1, args("token-one"));
        assert!(alive(runs[1].0));

        corral.answer(tunnel("token-two", 2, None));
        connector.step(&corral, after(start, 120_000));
        let runs = cloudflared(&bin, 3);
        assert!(!alive(runs[1].0));
        assert_eq!(runs[2].1, args("token-two"));
        assert!(alive(runs[2].0));
    }

    #[test]
    fn an_answer_without_a_tunnel_ends_cloudflared_and_takes_the_address_off_lo() {
        let bin = bin("gone");
        let corral = Fake::answering(tunnel("token-one", 1, Some("100.64.0.7")));
        let mut connector = Connector::new(bin.as_os_str(), CADENCE);
        let start = Instant::now();
        connector.step(&corral, start);
        let running = cloudflared(&bin, 1)[0].0;

        corral.answer(no_tunnel());
        connector.step(&corral, after(start, 60_000));
        assert!(!alive(running));
        assert_eq!(
            busybox(&bin),
            [
                "ip addr replace 100.64.0.7/32 dev lo",
                "ip addr del 100.64.0.7/32 dev lo",
            ]
        );
        for (at, asked) in [(74_999, 2), (75_000, 3)] {
            connector.step(&corral, after(start, at));
            assert_eq!(corral.asked.get(), asked, "asking goes on, at {at}ms");
        }
        assert_eq!(cloudflared(&bin, 1).len(), 1);
    }

    #[test]
    fn cloudflared_that_ends_runs_again_after_5_seconds() {
        let bin = bin("restart");
        std::fs::write(bin.join("crash"), "").unwrap();
        let corral = Fake::answering(tunnel("token-one", 1, None));
        let mut connector = Connector::new(bin.as_os_str(), CADENCE);
        let start = Instant::now();
        connector.step(&corral, start);
        let ended = cloudflared(&bin, 1)[0].0;
        let seen = after(start, 1_000);
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(ended) {
            assert!(
                Instant::now() < deadline,
                "the connector never saw cloudflared end"
            );
            connector.step(&corral, seen);
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(
            connector.step(&corral, after(start, 5_600)),
            Duration::from_millis(400),
            "it wakes when cloudflared is due to run again"
        );
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(cloudflared(&bin, 1).len(), 1);
        connector.step(&corral, after(start, 6_000));
        assert_eq!(cloudflared(&bin, 2)[1].1, args("token-one"));
        assert_eq!(corral.asked.get(), 1);
    }

    #[test]
    fn what_runs_goes_on_while_corral_cannot_answer() {
        let bin = bin("unanswered");
        let corral = Fake::answering(tunnel("token-one", 1, Some("100.64.0.7")));
        let mut connector = Connector::new(bin.as_os_str(), CADENCE);
        let start = Instant::now();
        connector.step(&corral, start);
        let running = cloudflared(&bin, 1)[0].0;

        corral.unreachable();
        connector.step(&corral, after(start, 60_000));
        corral.refuse(503, json!({"error": "Corral is starting"}));
        connector.step(&corral, after(start, 120_000));
        corral.answer(json!({"token": "token-two"}));
        connector.step(&corral, after(start, 180_000));
        connector.step(&corral, after(start, 239_999));
        assert_eq!(corral.asked.get(), 4, "it keeps asking every 60 seconds");
        assert!(alive(running));
        assert_eq!(cloudflared(&bin, 1).len(), 1);
        assert_eq!(busybox(&bin), ["ip addr replace 100.64.0.7/32 dev lo"]);
    }

    #[test]
    fn a_debug_print_never_shows_the_token() {
        let tunnel = Tunnel {
            token: "token-secret".to_owned(),
            ingress_version: 4,
        };
        let printed = format!("{tunnel:?}");
        assert!(!printed.contains("token-secret"), "{printed}");
        assert!(printed.contains('4'), "{printed}");
    }
}
