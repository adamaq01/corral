use std::time::Duration;

use axum::http::StatusCode;
use corral_api::testing::{Browser, api};
use corral_api::{router, session};
use corral_core::fakes::World;
use serde_json::json;

#[tokio::test]
async fn a_minted_session_signs_its_member_in_until_its_ttl_ends() {
    let world = World::new();
    let adam = world.member("adam").await;
    let api = api(&world);
    let key = api.session_key.clone();
    let mut browser = Browser::new(&router(api, Vec::new()), "192.0.2.7:40000");
    let minted = session::mint(&key, adam.id, Duration::from_secs(1));
    browser.cookies.insert(session::COOKIE.to_owned(), minted);

    let me = browser.get("/api/me").await;
    assert_eq!(me.status, StatusCode::OK, "{}", me.text());
    assert_eq!(me.json()["handle"], "adam");

    tokio::time::sleep(Duration::from_millis(1100)).await;
    let me = browser.get("/api/me").await;
    assert_eq!(me.status, StatusCode::UNAUTHORIZED);
    assert_eq!(me.json(), json!({ "error": "not signed in" }));
}
