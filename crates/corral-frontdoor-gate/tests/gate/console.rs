//! `corral-console` over a real pty and without one, and the member session the server mints for
//! its login, with the public API beside the gate's routes.

use std::process::Stdio;
use std::time::Duration;

use corral_core::app::NewSharedEntry;
use corral_core::domain::{SandboxId, SandboxStatus, Shared, Target, VariableName};
use corral_core::fakes::{EngineCall, admin_proof, entry, links, sandbox_name};
use corral_frontdoor_gate::Limits;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::fixture::{CONSOLE_SESSION_SECS, Container, Fixture, docker_available, eventually};
use crate::pty::Pty;
use crate::pty::keys::{DOWN, ENTER, SPACE, TAB};

const CONSOLE_SESSION: &str = "/gate/console-session";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_console_session_is_minted_for_a_login_and_refused_for_an_unknown_handle() {
    let f = Fixture::without_container(Limits::default()).await;
    let http = reqwest::Client::new();

    let minted = f
        .ask_server(CONSOLE_SESSION, &json!({ "username": "main.adam" }))
        .await;
    assert_eq!(minted["state"], "minted", "{minted}");
    assert_eq!(minted["expiresInSecs"], CONSOLE_SESSION_SECS);
    assert_eq!(minted["web"], links().web);
    let cookie = minted["cookie"].as_str().unwrap();
    let me = http
        .get(format!("{}/api/me", f.internal))
        .header("cookie", format!("corral_session={cookie}"))
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), StatusCode::OK);
    assert_eq!(me.json::<Value>().await.unwrap()["handle"], "adam");

    let refused = f
        .ask_server(CONSOLE_SESSION, &json!({ "username": "nobody" }))
        .await;
    assert_eq!(
        refused,
        json!({ "state": "refused", "reason": "there is no user nobody" })
    );

    let without_secret = http
        .post(format!("{}{CONSOLE_SESSION}", f.internal))
        .json(&json!({ "username": "adam" }))
        .send()
        .await
        .unwrap();
    assert_eq!(without_secret.status(), StatusCode::UNAUTHORIZED);
}

const EMPTY: &str = "No sandbox yet. Press n to make one.";

/// Adam's `main`, then `work`, asleep, and `scratch`.
async fn three(f: &Fixture) {
    for name in ["work", "scratch"] {
        f.world.sandbox(&f.adam, name).await;
    }
    f.world
        .sandboxes
        .stop(&f.adam, &sandbox_name("work"))
        .await
        .unwrap();
}

/// `corral-console` as `username` on a terminal of 80 by 24 that calls itself `term`.
fn console(f: &Fixture, username: &str, term: &str) -> Pty {
    Pty::ssh(
        &f.ssh_args(username, &["-t", "corral-console"]),
        term,
        24,
        80,
        f.dir.path(),
    )
}

/// The lines of the screen, each without the frame and its indentation.
fn framed(screen: &str) -> Vec<&str> {
    screen
        .lines()
        .map(|line| line.trim_matches(|c: char| c == '│' || c.is_whitespace()))
        .filter(|line| !line.is_empty())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_console_lists_a_members_sandboxes_whichever_login_opens_it() {
    let f = Fixture::without_container(Limits::default()).await;
    three(&f).await;
    for username in ["main.adam", "adam"] {
        let mut pty = console(&f, username, "xterm-256color");
        let screen = pty.until(" s ago").await;
        assert!(pty.full_screen(), "{username}: no full screen\n{screen}");
        let lines = framed(&screen);
        let heading = lines
            .iter()
            .position(|line| line.starts_with("Name"))
            .unwrap_or_else(|| panic!("{username}: no table\n{screen}"));
        assert!(
            lines[heading + 1].starts_with("> main     running   yes"),
            "{screen}"
        );
        assert!(
            lines[heading + 2].starts_with("work     sleeping"),
            "{screen}"
        );
        assert!(
            lines[heading + 3].starts_with("scratch  running"),
            "{screen}"
        );
        assert!(
            screen.contains("SSH      ssh -p 48291 main.adam@"),
            "{username}: no detail of main\n{screen}"
        );
        pty.send(b"q");
        assert_eq!(pty.exited().await, 0, "{username}");
        assert!(
            !pty.full_screen(),
            "{username}: the screen is not given back"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_with_no_sandbox_sees_how_to_make_one() {
    let f = Fixture::without_container(Limits::default()).await;
    f.world
        .sandboxes
        .delete(&f.adam, &sandbox_name("main"))
        .await
        .unwrap();
    let mut pty = console(&f, "adam", "xterm-256color");
    pty.until(EMPTY).await;
    pty.send(b"\x1b");
    assert_eq!(pty.exited().await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_a_dumb_terminal_or_without_one_the_console_lists_the_sandboxes_on_lines() {
    let f = Fixture::without_container(Limits::default()).await;
    three(&f).await;
    let mut pty = console(&f, "main.adam", "dumb");
    let screen = pty.until("  3) scratch").await;
    assert!(screen.contains("  1) main     running   yes"), "{screen}");
    assert!(screen.contains("  2) work     sleeping"), "{screen}");
    pty.send(b"?\r");
    pty.until("Type n to make a sandbox, Enter to list your sandboxes again, or q to leave.")
        .await;
    pty.send(b"q\r");
    assert_eq!(pty.exited().await, 0);
    let raw = pty.raw();
    assert!(
        !raw.contains("\x1b[?1049h"),
        "a full screen on a dumb terminal"
    );
    assert!(!raw.contains("\x1b[0;"), "colors on a dumb terminal");

    let mut ssh = f
        .ssh_command("adam", &["corral-console"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = ssh.stdout.take().unwrap();
    let mut shown = Vec::new();
    let listed = tokio::time::timeout(Duration::from_secs(30), async {
        let mut buffer = [0; 4096];
        while !String::from_utf8_lossy(&shown).contains("  3) scratch") {
            let read = stdout.read(&mut buffer).await.unwrap();
            assert_ne!(read, 0, "{}", String::from_utf8_lossy(&shown));
            shown.extend_from_slice(&buffer[..read]);
        }
    })
    .await;
    let shown = String::from_utf8_lossy(&shown).into_owned();
    assert!(listed.is_ok(), "no list without a terminal: {shown:?}");
    assert!(shown.contains("  1) main     running   yes"), "{shown:?}");
    assert!(!shown.contains('\x1b'), "{shown:?}");
    ssh.stdin.take().unwrap().write_all(b"q\n").await.unwrap();
    let status = tokio::time::timeout(Duration::from_secs(30), ssh.wait())
        .await
        .expect("ssh finished")
        .unwrap();
    assert_eq!(status.code(), Some(0));
}

async fn names(f: &Fixture) -> Vec<String> {
    let views = f.world.sandboxes.list(&f.adam).await.unwrap();
    views
        .into_iter()
        .map(|view| view.sandbox.name.to_string())
        .collect()
}

async fn status_of(f: &Fixture, name: &str) -> SandboxStatus {
    let view = f.world.sandboxes.get(&f.adam, &sandbox_name(name)).await;
    view.unwrap().status
}

/// The stops the engine was asked for of sandbox `id`.
fn stops(f: &Fixture, id: &SandboxId) -> usize {
    let calls = f.world.engine.calls();
    let stopped = |call: &&EngineCall| matches!(call, EngineCall::Stop(stopped) if stopped == id);
    calls.iter().filter(stopped).count()
}

/// Whether the console lists sandbox `name` in a row of its table.
fn listed(screen: &str, name: &str) -> bool {
    let row = format!("{name}  ");
    framed(screen)
        .iter()
        .any(|line| line.trim_start_matches("> ").starts_with(&row))
}

/// Waits for `wanted` within one refresh of the list.
async fn within_a_refresh(pty: &Pty, wanted: &str) -> String {
    tokio::time::timeout(Duration::from_secs(6), pty.until(wanted))
        .await
        .unwrap_or_else(|_| panic!("no {wanted:?} within a refresh:\n{}", pty.screen()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sleep_shows_the_apis_refusal_or_the_row_follows_and_is_asked_for_once() {
    let f = Fixture::without_container(Limits::default()).await;
    three(&f).await;
    let mut pty = console(&f, "adam", "xterm-256color");
    pty.until(" s ago").await;

    f.world
        .engine
        .refuse_stops(Some("a session holds main awake"));
    pty.send(b"s");
    let refused = "conflict: a session holds main awake";
    let screen = pty.until(refused).await;
    let lines = framed(&screen);
    let row = lines
        .iter()
        .position(|line| line.starts_with("> main     running"))
        .unwrap_or_else(|| panic!("no main row\n{screen}"));
    assert_eq!(lines[row + 1], refused, "not beside its row\n{screen}");
    pty.send(b"j");
    eventually("the refusal to go", Duration::from_secs(10), || {
        !pty.screen().contains(refused)
    })
    .await;
    pty.send(b"k");

    f.world.engine.refuse_stops(None);
    let held = f.world.engine.hold_stops().await;
    pty.send(b"s");
    eventually("the second stop", Duration::from_secs(10), || {
        stops(&f, &f.main.id) == 2
    })
    .await;
    pty.send(b"s");
    pty.until("Still working...").await;
    drop(held);
    pty.until("main is going to sleep.").await;
    within_a_refresh(&pty, "> main     sleeping").await;
    assert_eq!(stops(&f, &f.main.id), 2, "a sleep asked for twice");
    assert_eq!(status_of(&f, "main").await, SandboxStatus::Sleeping);
    pty.send(b"q");
    assert_eq!(pty.exited().await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_session_is_minted_again_and_one_that_cannot_be_ends_the_console() {
    let f = Fixture::with_console_sessions_of(1).await;
    three(&f).await;
    let mut pty = console(&f, "adam", "xterm-256color");
    pty.until(" s ago").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    pty.send(DOWN);
    pty.send(b"w");
    pty.until("work is waking.").await;
    assert_eq!(status_of(&f, "work").await, SandboxStatus::Running);

    let root = admin_proof(&f.world.admin("root").await);
    f.world
        .accounts
        .set_enabled(&root, f.adam.id, false)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    pty.send(b"r");
    pty.until("corral: Your session ended. Open the console again.")
        .await;
    assert!(!pty.full_screen(), "the screen is not given back");
    assert_eq!(pty.exited().await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_takes_the_typed_name_and_refuses_another_before_asking_the_api() {
    let f = Fixture::without_container(Limits::default()).await;
    three(&f).await;
    let mut pty = console(&f, "adam", "xterm-256color");
    pty.until(" s ago").await;
    pty.send(DOWN);
    pty.send(DOWN);
    pty.send(b"x");
    pty.until("Type scratch to delete it, or press Esc to keep it:")
        .await;
    pty.send(b"scratc");
    pty.send(ENTER);
    pty.until("Problem: that is not scratch").await;
    assert_eq!(names(&f).await, ["main", "work", "scratch"]);
    let deleted = |call: &EngineCall| matches!(call, EngineCall::Delete(_));
    assert!(!f.world.engine.calls().iter().any(deleted));

    pty.send(b"h");
    pty.send(ENTER);
    pty.until("scratch is being deleted.").await;
    tokio::time::timeout(Duration::from_secs(6), async {
        while listed(&pty.screen(), "scratch") {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the row stays past a refresh:\n{}", pty.screen()));
    assert_eq!(names(&f).await, ["main", "work"]);
    pty.send(b"q");
    assert_eq!(pty.exited().await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_lines_an_action_takes_the_sandboxs_number_with_the_same_confirmations() {
    let f = Fixture::without_container(Limits::default()).await;
    three(&f).await;
    let mut pty = console(&f, "main.adam", "dumb");
    pty.until("  3) scratch").await;
    pty.send(b"w 2\r");
    pty.until("work is waking.").await;
    assert_eq!(status_of(&f, "work").await, SandboxStatus::Running);
    pty.send(b"x 3\r");
    pty.until("Type scratch to delete it, or press Enter to keep it: ")
        .await;
    pty.send(b"main\r");
    pty.until("Problem: that is not scratch").await;
    assert_eq!(names(&f).await, ["main", "work", "scratch"]);
    pty.send(b"scratch\r");
    pty.until("scratch is being deleted.").await;
    assert_eq!(names(&f).await, ["main", "work"]);
    pty.send(b"q\r");
    assert_eq!(pty.exited().await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n_makes_a_sandbox_through_the_installer_and_comes_back_with_it_selected() {
    let f = Fixture::without_container(Limits::default()).await;
    let mut pty = console(&f, "adam", "xterm-256color");
    pty.until(" s ago").await;
    pty.send(b"n");
    pty.until("Name the new sandbox").await;
    pty.send(b"fresh");
    pty.send(ENTER);
    pty.until("Choose the image:").await;
    pty.send(ENTER);
    pty.until("Choose the size:").await;
    pty.send(DOWN);
    pty.send(ENTER);
    pty.until("Clone a repository into the new sandbox?").await;
    pty.send(ENTER);
    let screen = pty.until("Create it?").await;
    for wanted in ["Sandbox      fresh.adam", "Size         LARGE (large)"] {
        assert!(screen.contains(wanted), "no {wanted:?} in\n{screen}");
    }
    pty.send(ENTER);
    pty.until("fresh is made.").await;
    let screen = within_a_refresh(&pty, "> fresh").await;
    assert!(pty.full_screen(), "the console left\n{screen}");
    let fresh = f.world.sandboxes.get(&f.adam, &sandbox_name("fresh")).await;
    assert_eq!(fresh.unwrap().sandbox.size.as_str(), "large");
    pty.send(b"q");
    assert_eq!(pty.exited().await, 0);
}

fn variable(name: &str) -> Target {
    Target::Variable(VariableName::parse(name).unwrap())
}

/// The entries sandbox `name` gets, by target, as the API lists them to adam.
async fn attached(f: &Fixture, name: &str) -> Vec<String> {
    let minted = f
        .ask_server(CONSOLE_SESSION, &json!({ "username": "adam" }))
        .await;
    let cookie = minted["cookie"].as_str().unwrap();
    let listed: Value = reqwest::Client::new()
        .get(format!("{}/api/sandboxes/{name}/setup", f.internal))
        .header("cookie", format!("corral_session={cookie}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let targets = listed.as_array().unwrap().iter();
    targets
        .map(|held| held["entry"]["target"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tab_shows_the_setup_where_space_attaches_and_detaches_an_entry_without_its_value() {
    let f = Fixture::without_container(Limits::default()).await;
    let root = admin_proof(&f.world.admin("root").await);
    let gateway = NewSharedEntry {
        shared: Shared::Required,
        entry: entry(variable("GATEWAY_URL"), "https://gateway.example"),
    };
    f.world.setup.create_shared(&root, gateway).await.unwrap();
    f.world
        .entry(&f.adam, variable("EDITOR"), "vim-plain-value", false)
        .await;
    let mut pty = console(&f, "adam", "xterm-256color");
    pty.until(" s ago").await;
    pty.send(TAB);
    let screen = pty.until("[ ] EDITOR").await;
    assert!(screen.contains("Sandbox: main"), "{screen}");
    assert!(screen.contains("Required by your admin"), "{screen}");
    for value in ["vim-plain-value", "gateway.example"] {
        assert!(!screen.contains(value), "{value} shows\n{screen}");
    }
    assert_eq!(attached(&f, "main").await, ["GATEWAY_URL"]);

    pty.send(SPACE);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let screen = pty.screen();
    assert!(!screen.contains("is required in every sandbox"), "{screen}");
    assert!(!screen.contains("GATEWAY_URL is"), "{screen}");
    pty.send(DOWN);
    pty.until("> [ ] EDITOR").await;
    pty.send(SPACE);
    pty.until("EDITOR is attached to main.").await;
    assert_eq!(attached(&f, "main").await, ["GATEWAY_URL", "EDITOR"]);
    within_a_refresh(&pty, "> [x] EDITOR").await;
    pty.send(SPACE);
    pty.until("EDITOR is detached from main.").await;
    assert_eq!(attached(&f, "main").await, ["GATEWAY_URL"]);
    within_a_refresh(&pty, "> [ ] EDITOR").await;

    pty.send(TAB);
    pty.until("> main  running").await;
    pty.send(b"q");
    assert_eq!(pty.exited().await, 0);
}

/// An agent holding the fixture's key, as `SSH_AUTH_SOCK` and its pid.
async fn agent(f: &Fixture) -> (String, String) {
    let started = tokio::process::Command::new("ssh-agent")
        .arg("-s")
        .output()
        .await
        .unwrap();
    let said = String::from_utf8(started.stdout).unwrap();
    let variable = |name: &str| {
        let start = said.find(&format!("{name}=")).unwrap() + name.len() + 1;
        said[start..].split(';').next().unwrap().to_owned()
    };
    let (socket, pid) = (variable("SSH_AUTH_SOCK"), variable("SSH_AGENT_PID"));
    let added = tokio::process::Command::new("ssh-add")
        .arg(f.key())
        .env("SSH_AUTH_SOCK", &socket)
        .output()
        .await
        .unwrap();
    assert!(added.status.success(), "{added:?}");
    (socket, pid)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enter_opens_a_shell_in_the_chosen_sandbox_waking_it_or_says_why_it_cannot() {
    if !docker_available() {
        return;
    }
    let f = Fixture::new(Limits::default()).await;
    let work = f.world.sandbox(&f.adam, "work").await.id;
    let container = tokio::task::spawn_blocking(move || Container::start(&work))
        .await
        .unwrap();
    f.inside("echo inside-main > /tmp/where");
    container.exec("echo inside-work > /tmp/where");
    let (socket, pid) = agent(&f).await;
    let args = f.ssh_args(
        "adam",
        &["-o", "SetEnv=LANG=C.UTF-8", "-A", "-t", "corral-console"],
    );
    let open = || Pty::ssh_with_agent(&args, "xterm-256color", 24, 80, f.dir.path(), &socket);

    let mut pty = open();
    pty.until(" s ago").await;
    pty.send(DOWN);
    pty.until("> work  running").await;
    pty.send(ENTER);
    eventually("the shell", Duration::from_secs(30), || !pty.full_screen()).await;
    pty.send(b"echo \"$(cat /tmp/where) $(stty size) $TERM $LANG $(ssh-add -L | cut -c40-60)\"\r");
    let key: String = f.public_key.chars().skip(39).take(21).collect();
    pty.until(&format!("inside-work 24 80 xterm-256color C.UTF-8 {key}"))
        .await;
    pty.send(b"exit 3\r");
    assert_eq!(pty.exited().await, 3);

    f.world
        .sandboxes
        .stop(&f.adam, &sandbox_name("work"))
        .await
        .unwrap();
    f.world
        .engine
        .set_running_limit(Some("one sandbox runs at a time"));
    let mut pty = open();
    pty.until(" s ago").await;
    pty.send(DOWN);
    pty.until("> work  sleeping").await;
    pty.send(ENTER);
    pty.until("cannot wake sandbox work: one sandbox runs at a time")
        .await;
    assert!(pty.full_screen(), "the console left");
    pty.send(b"q");
    assert_eq!(pty.exited().await, 0);

    f.world.engine.set_running_limit(None);
    f.world.engine.set_waking(true);
    let mut pty = open();
    pty.until(" s ago").await;
    pty.send(DOWN);
    pty.send(ENTER);
    pty.until("Waking work... 1 s").await;
    f.world.engine.set_waking(false);
    eventually("the shell", Duration::from_secs(30), || !pty.full_screen()).await;
    pty.send(b"cat /tmp/where\r");
    pty.until("inside-work").await;
    pty.send(b"exit\r");
    assert_eq!(pty.exited().await, 0);

    let _ = tokio::process::Command::new("kill").arg(pid).status().await;
    drop(container);
}
