//! `corral-console` over a real pty and without one, and the member session the server mints for
//! its login, with the public API beside the gate's routes.

use std::process::Stdio;
use std::time::Duration;

use corral_core::fakes::sandbox_name;
use corral_frontdoor_gate::Limits;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::fixture::{CONSOLE_SESSION_SECS, Fixture};
use crate::pty::Pty;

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
    pty.until("Press Enter to list your sandboxes again, or type q to leave.")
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
