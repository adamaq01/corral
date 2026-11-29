//! A whole Corral, as `tests/e2e/compose.sh` runs one. The installer picks the size `roomy` and
//! the entry `E2E_PLAIN` beside those for new sandboxes, lands in the new sandbox's shell, and
//! finds both there. A gate restart leaves a sleeping sandbox asleep and a running one running.
//! Each test is skipped without the variables the script sets for it.

// Shared with the gate's tests, which use all of it.
#[allow(dead_code)]
#[path = "../gate/pty.rs"]
mod pty;

use std::path::Path;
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

/// Runs `docker compose` with `args` in the stack's directory.
async fn compose(dir: &Path, args: &[&str]) {
    let ran = tokio::process::Command::new("docker")
        .arg("compose")
        .args(args)
        .current_dir(dir)
        .output()
        .await
        .unwrap();
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "docker compose {args:?}: {stderr}");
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
