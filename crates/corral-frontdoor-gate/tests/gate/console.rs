//! The member session the server mints for a login, and the public API beside the gate's routes.

use corral_frontdoor_gate::Limits;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::fixture::{CONSOLE_SESSION_SECS, Fixture};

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
