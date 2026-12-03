//! A whole Corral, as `tests/e2e/compose.sh` runs one. The installer picks the size `roomy` and
//! the entry `E2E_PLAIN` beside those for new sandboxes, lands in the new sandbox's shell, and
//! finds both there. A gate restart leaves a sleeping sandbox asleep and a running one running.
//! Herdr's line to a sandbox reaches it again once the sandbox is replaced under the line. Each
//! test is skipped without the variables the script sets for it.

// Shared with the gate's tests, which use all of it.
#[allow(dead_code)]
#[path = "../gate/pty.rs"]
mod pty;

use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use pty::Pty;
use pty::keys::{DOWN, ENTER, SPACE};
use reqwest::{Method, header};
use serde_json::{Value, json};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_installer_makes_a_sandbox_of_a_whole_corral_and_opens_its_shell() {
    let (Some(config), Some(key), Some(login)) = (
        std::env::var_os("CORRAL_E2E_SSH_CONFIG"),
        std::env::var_os("CORRAL_E2E_SSH_KEY"),
        std::env::var_os("CORRAL_E2E_LOBBY_LOGIN"),
    ) else {
        eprintln!("skipped: tests/e2e/compose.sh runs this against its stack");
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let args: Vec<String> = ["-F".into(), config, "-i".into(), key, login.clone()]
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let login = login.to_string_lossy().into_owned();
    let name = login
        .split_once('@')
        .map_or(login.as_str(), |(user, _)| user);
    let mut pty = Pty::ssh(&args, "xterm-256color", 24, 80, home.path());

    pty.until("Choose the image:").await;
    pty.send(ENTER);
    pty.until("> Small (small)").await;
    pty.send(DOWN);
    pty.send(ENTER);
    pty.until("[ ] E2E_PLAIN  variable").await;
    pty.send(SPACE);
    pty.send(ENTER);
    pty.until("Clone a repository into the new sandbox?").await;
    pty.send(ENTER);
    let summary = pty.until("Create it?").await;
    assert!(summary.contains("Size         Roomy (roomy)"), "{summary}");
    assert!(
        summary.contains("Setup        E2E_PLAIN, E2E_TOKEN"),
        "{summary}"
    );
    pty.send(ENTER);
    let began = std::time::Instant::now();
    while pty.full_screen() {
        assert!(began.elapsed().as_secs() < 120, "{}", pty.screen());
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    pty.send(b"corral status; echo \"plain=$E2E_PLAIN token=${E2E_TOKEN:+set}\"\r");
    let screen = pty.until("plain=plain-value token=set").await;
    assert!(screen.contains(&format!("Sandbox     {name}")), "{screen}");
    assert!(screen.contains("State       running"), "{screen}");
    pty.send(b"exit\r");
    assert_eq!(pty.exited().await, 0);
}

#[tokio::test]
async fn a_gate_restart_leaves_every_sandbox_in_the_state_it_was() {
    let (Some(url), Some(password), Some(stack)) = (
        std::env::var_os("CORRAL_E2E_URL"),
        std::env::var_os("CORRAL_E2E_ADMIN_PASSWORD"),
        std::env::var_os("CORRAL_E2E_COMPOSE_DIR"),
    ) else {
        eprintln!("skipped: tests/e2e/compose.sh runs this against its stack");
        return;
    };
    let api = Api::sign_in(&url.to_string_lossy(), "adam", &password.to_string_lossy()).await;
    api.call(Method::POST, "/api/sandboxes/main/wake", None)
        .await;
    let asleep = json!({ "name": "asleep" });
    api.call(Method::POST, "/api/sandboxes", Some(asleep)).await;
    api.call(Method::POST, "/api/sandboxes/asleep/sleep", None)
        .await;
    let before = api.states().await;
    assert_eq!(before, ["running", "sleeping"]);

    compose(Path::new(&stack), &["restart", "gate"]).await;
    compose(Path::new(&stack), &["up", "--detach", "--wait"]).await;
    let restarted = Instant::now();
    while restarted.elapsed() < Duration::from_mins(1) {
        let after = api.states().await;
        assert_eq!(after, before, "{:?} after the restart", restarted.elapsed());
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    api.call(Method::DELETE, "/api/sandboxes/asleep", None)
        .await;
}

#[tokio::test]
async fn a_herdr_line_survives_its_sandbox_being_replaced() {
    let (Some(url), Some(password), Some(stack), Some(config), Some(key)) = (
        std::env::var_os("CORRAL_E2E_URL"),
        std::env::var_os("CORRAL_E2E_ADMIN_PASSWORD"),
        std::env::var_os("CORRAL_E2E_COMPOSE_DIR"),
        std::env::var_os("CORRAL_E2E_SSH_CONFIG"),
        std::env::var_os("CORRAL_E2E_SSH_KEY"),
    ) else {
        eprintln!("skipped: tests/e2e/compose.sh runs this against its stack");
        return;
    };
    let stack = Path::new(&stack);
    let api = Api::sign_in(&url.to_string_lossy(), "adam", &password.to_string_lossy()).await;
    let replaced = json!({ "name": "replaced" });
    api.call(Method::POST, "/api/sandboxes", Some(replaced))
        .await;
    let hc = Hc::new();
    let via = format!(
        "ssh -F {} -i {} replaced.adam@corral-e2e",
        config.to_string_lossy(),
        key.to_string_lossy()
    );
    hc.ok(&["machine", "add", "--name", "replaced", "--via", &via])
        .await;
    hc.connected("replaced").await;
    hc.ok(&[
        "run", "--on", "replaced", "--bg", "--name", "held", "sleep", "600",
    ])
    .await;
    let exec = ["exec", "--on", "replaced", "echo", "ok"];
    assert_eq!(hc.ok(&exec).await, "ok");
    let lines = herdr_lines(&compose(stack, &["logs", "--no-color", "gate"]).await);

    api.call(Method::POST, "/api/sandboxes/replaced/restart", None)
        .await;
    let restarted = Instant::now();
    let mut tried = Vec::new();
    loop {
        let left = Duration::from_secs(90).saturating_sub(restarted.elapsed());
        assert!(
            !left.is_zero(),
            "no ok within 90 s of the restart: {tried:?}"
        );
        match hc.within(left, &exec).await {
            Some(ran) if ran.status.success() && ran.stdout == b"ok\n" => break,
            ran => tried.push(ran),
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let logs = compose(stack, &["logs", "--no-color", "gate"]).await;
    assert!(
        logs.lines().any(|line| line.contains("replaced.adam")
            && line.contains("the sandbox's Herdr core went away")),
        "{logs}"
    );
    assert_eq!(herdr_lines(&logs), lines, "Herdr kept its line: {logs}");
    drop(hc);
    api.call(Method::DELETE, "/api/sandboxes/replaced", None)
        .await;
}

/// How many Herdr lines to `replaced` the gate opened.
fn herdr_lines(logs: &str) -> usize {
    logs.lines()
        .filter(|line| {
            line.contains("opened a session")
                && line.contains("replaced.adam")
                && line.contains("kind=herdr")
        })
        .count()
}

/// Herdr's `hc` with a home of its own, whose server stops once it drops.
struct Hc {
    home: tempfile::TempDir,
}

impl Hc {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(home.path().join("run"))
            .unwrap();
        Self { home }
    }

    fn command(&self, args: &[&str]) -> std::process::Command {
        let mut command = std::process::Command::new("hc");
        command
            .args(args)
            .env("HOME", self.home.path())
            .env("XDG_RUNTIME_DIR", self.home.path().join("run"))
            .stdin(Stdio::null());
        command
    }

    /// What `hc` printed, unless it took longer than `limit`.
    async fn within(&self, limit: Duration, args: &[&str]) -> Option<Output> {
        let mut command = tokio::process::Command::from(self.command(args));
        let ran = command.kill_on_drop(true).output();
        tokio::time::timeout(limit, ran)
            .await
            .ok()
            .map(Result::unwrap)
    }

    /// What `hc` printed, trimmed, once it succeeded.
    async fn ok(&self, args: &[&str]) -> String {
        let ran = self.within(Duration::from_mins(1), args).await;
        let ran = ran.unwrap_or_else(|| panic!("hc {args:?} took over a minute"));
        assert!(ran.status.success(), "hc {args:?}: {ran:?}");
        String::from_utf8_lossy(&ran.stdout).trim().to_owned()
    }

    /// Waits until Herdr holds a line to `machine`.
    async fn connected(&self, machine: &str) {
        let began = Instant::now();
        loop {
            let listed: Value =
                serde_json::from_str(&self.ok(&["machine", "ls", "--json"]).await).unwrap();
            let machines = listed.get("machines").unwrap_or(&listed);
            let state = machines
                .as_array()
                .unwrap()
                .iter()
                .find(|listed| listed["name"] == machine)
                .map(|listed| listed["state"].clone());
            if state == Some(json!("connected")) {
                return;
            }
            assert!(
                began.elapsed() < Duration::from_secs(30),
                "{machine} is {state:?}"
            );
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

impl Drop for Hc {
    fn drop(&mut self) {
        let _ = self.command(&["server", "stop"]).output();
    }
}

/// Runs `docker compose` with `args` in the stack's directory, and returns what it printed.
async fn compose(dir: &Path, args: &[&str]) -> String {
    let ran = tokio::process::Command::new("docker")
        .arg("compose")
        .args(args)
        .current_dir(dir)
        .output()
        .await
        .unwrap();
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "docker compose {args:?}: {stderr}");
    String::from_utf8_lossy(&ran.stdout).into_owned()
}

/// Corral's web API, as a person signed in with a local account.
struct Api {
    http: reqwest::Client,
    base: String,
    cookies: String,
}

impl Api {
    async fn sign_in(base: &str, username: &str, password: &str) -> Self {
        let http = reqwest::Client::new();
        let base = base.trim_end_matches('/').to_owned();
        let credentials = json!({ "username": username, "password": password });
        let signed_in = http
            .post(format!("{base}/auth/local/login"))
            .json(&credentials)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let cookies = signed_in
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|cookie| cookie.to_str().ok()?.split(';').next())
            .collect::<Vec<_>>()
            .join("; ");
        Self {
            http,
            base,
            cookies,
        }
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header(header::COOKIE, &self.cookies)
            .header(header::CONTENT_TYPE, "application/json");
        let request = match body {
            Some(body) => request.body(body.to_string()),
            None => request,
        };
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "{path}: {status} {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    /// The states of `main` and `asleep`.
    async fn states(&self) -> Vec<String> {
        let mut states = Vec::new();
        for sandbox in ["main", "asleep"] {
            let path = format!("/api/sandboxes/{sandbox}");
            let shown = self.call(Method::GET, &path, None).await;
            states.push(shown["state"].as_str().unwrap_or_default().to_owned());
        }
        states
    }
}
