use axum::Router;
use axum::http::StatusCode;
use corral_api::router;
use corral_api::testing::{Browser, Reply, api, trusting_provider};
use corral_core::app::{AllowedPorts, Configured};
use corral_core::domain::{Port, Role};
use corral_core::fakes::{PROVIDER, World};
use serde_json::{Value, json};

struct Corral {
    app: Router,
    world: World,
}

impl Corral {
    fn new() -> Self {
        Self::over(World::new())
    }

    fn over(world: World) -> Self {
        Self {
            app: router(api(&world), vec![trusting_provider(PROVIDER)]),
            world,
        }
    }

    async fn signed_in(&self, handle: &str, role: Role) -> Browser {
        let mut browser = Browser::new(&self.app, "192.0.2.10:50000");
        let login = json!({ "subject": handle, "username": handle, "role": role });
        let reply = browser.post("/auth/test/login", login).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        browser
    }
}

async fn put(browser: &mut Browser, uri: &str, body: Value) -> Reply {
    browser.call("PUT", uri, Some(body)).await
}

fn ports(ports: &[(u16, &str)]) -> Value {
    json!({
        "ports": ports
            .iter()
            .map(|(number, protocol)| json!({ "number": number, "protocol": protocol }))
            .collect::<Vec<_>>(),
    })
}

fn answered(reply: &Reply, status: StatusCode, error: &str) {
    assert_eq!(reply.status, status, "{}", reply.text());
    assert_eq!(reply.json(), json!({ "error": error }));
}

fn mentions(reply: &Reply, status: StatusCode, part: &str) {
    assert_eq!(reply.status, status, "{}", reply.text());
    let error = reply.json()["error"].as_str().unwrap().to_owned();
    assert!(error.contains(part), "{error:?} does not mention {part:?}");
}

#[tokio::test]
async fn a_member_asks_for_reach_and_sees_the_address_after_a_restart() {
    let corral = Corral::new();
    let mut root = corral.signed_in("root", Role::Admin).await;
    let mut adam = corral.signed_in("adam", Role::Member).await;
    let offered = put(
        &mut root,
        "/api/admin/settings/reach",
        json!({ "enabled": true }),
    )
    .await;
    assert_eq!(offered.status, StatusCode::NO_CONTENT, "{}", offered.text());
    let created = adam.post("/api/sandboxes", json!({ "name": "main" })).await;
    assert_eq!(created.json()["reach"], Value::Null);

    let asked = put(
        &mut adam,
        "/api/sandboxes/main/reach",
        ports(&[(8080, "tcp"), (9000, "udp")]),
    )
    .await;
    assert_eq!(asked.status, StatusCode::OK, "{}", asked.text());
    let wanted = json!([
        { "number": 8080, "protocol": "tcp" },
        { "number": 9000, "protocol": "udp" },
    ]);
    assert_eq!(
        asked.json()["reach"],
        json!({
            "requested": wanted,
            "ports": [],
            "address": null,
            "pending": true,
            "stale": true,
        })
    );

    let restarted = adam.post("/api/sandboxes/main/restart", json!({})).await;
    assert_eq!(restarted.status, StatusCode::NO_CONTENT);
    let applied = json!({
        "requested": wanted,
        "ports": wanted,
        "address": "10.0.0.1",
        "pending": false,
        "stale": false,
    });
    assert_eq!(
        adam.get("/api/sandboxes/main").await.json()["reach"],
        applied
    );
    assert_eq!(adam.get("/api/sandboxes").await.json()[0]["reach"], applied);
    assert_eq!(
        root.get("/api/admin/sandboxes").await.json()[0]["reach"],
        applied
    );

    corral.world.engine.set_reach_pending();
    adam.post("/api/sandboxes/main/restart", json!({})).await;
    assert_eq!(
        adam.get("/api/sandboxes/main").await.json()["reach"],
        json!({
            "requested": wanted,
            "ports": wanted,
            "address": null,
            "pending": true,
            "stale": false,
        })
    );

    let cleared = adam.call("DELETE", "/api/sandboxes/main/reach", None).await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.text());
    assert_eq!(
        cleared.json()["reach"],
        json!({
            "requested": null,
            "ports": wanted,
            "address": null,
            "pending": false,
            "stale": true,
        }),
        "the ports in force answer until a restart"
    );
    assert_eq!(cleared.json()["name"], "main");
    adam.post("/api/sandboxes/main/restart", json!({})).await;
    assert_eq!(
        adam.get("/api/sandboxes/main").await.json()["reach"],
        Value::Null
    );
}

#[tokio::test]
async fn a_bad_port_is_refused_with_the_rule_it_breaks() {
    let corral = Corral::new();
    let mut adam = corral.signed_in("adam", Role::Member).await;
    adam.post("/api/sandboxes", json!({ "name": "main" })).await;
    for (body, rule) in [
        (ports(&[(22, "tcp")]), "port 22 is the sandbox's SSH port"),
        (ports(&[(0, "udp")]), "port 0/udp must be from 1 to 65535"),
        (ports(&[]), "a reach needs at least one port"),
        (
            ports(&[(8080, "tcp"), (8080, "tcp")]),
            "port 8080/tcp is listed twice",
        ),
    ] {
        let refused = put(&mut adam, "/api/sandboxes/main/reach", body).await;
        mentions(&refused, StatusCode::BAD_REQUEST, rule);
    }
    assert_eq!(
        adam.get("/api/sandboxes/main").await.json()["reach"],
        Value::Null
    );
}

#[tokio::test]
async fn reach_is_refused_when_not_offered_or_past_the_allowance_or_on_a_port_not_allowed() {
    let corral = Corral::new();
    let mut root = corral.signed_in("root", Role::Admin).await;
    let mut adam = corral.signed_in("adam", Role::Member).await;
    for name in ["main", "dev"] {
        adam.post("/api/sandboxes", json!({ "name": name })).await;
    }
    let web = || ports(&[(8080, "tcp")]);

    let not_offered = put(&mut adam, "/api/sandboxes/main/reach", web()).await;
    answered(
        &not_offered,
        StatusCode::BAD_REQUEST,
        "invalid: this Corral does not offer reach",
    );
    let offered = put(
        &mut root,
        "/api/admin/settings/reach",
        json!({ "enabled": true, "ports": ["8080/tcp", "3000/tcp"] }),
    )
    .await;
    assert_eq!(offered.status, StatusCode::NO_CONTENT, "{}", offered.text());
    let not_allowed = put(
        &mut adam,
        "/api/sandboxes/main/reach",
        ports(&[(9000, "udp")]),
    )
    .await;
    answered(
        &not_allowed,
        StatusCode::BAD_REQUEST,
        "invalid: port 9000/udp is not offered; the admin allows 8080/tcp, 3000/tcp",
    );
    let asked = put(&mut adam, "/api/sandboxes/main/reach", web()).await;
    assert_eq!(asked.status, StatusCode::OK, "{}", asked.text());
    let past = put(
        &mut adam,
        "/api/sandboxes/dev/reach",
        ports(&[(3000, "tcp")]),
    )
    .await;
    answered(
        &past,
        StatusCode::UNPROCESSABLE_ENTITY,
        "limit reached: you already have 1 sandbox with reach, the most this Corral allows",
    );
    assert_eq!(
        adam.get("/api/sandboxes/dev").await.json()["reach"],
        Value::Null
    );
    let missing = put(&mut adam, "/api/sandboxes/nope/reach", web()).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_admin_sets_reach_settings_with_config_fields_locked() {
    let corral = Corral::over(World::with_configured(Configured {
        reach_max_per_member: Some(2),
        reach_ports: Some(AllowedPorts::Only(vec![Port::parse("8080/tcp").unwrap()])),
        ..Configured::default()
    }));
    let mut root = corral.signed_in("root", Role::Admin).await;
    let settings = "/api/admin/settings/reach";
    assert_eq!(
        root.get(settings).await.json(),
        json!({
            "enabled": { "value": false, "source": "database" },
            "maxPerMember": { "value": 2, "source": "config" },
            "ports": { "value": ["8080/tcp"], "source": "config" },
        })
    );
    for (change, locked) in [
        (
            json!({ "maxPerMember": 3 }),
            "reach.max_per_member is set in config",
        ),
        (json!({ "ports": "any" }), "reach.ports is set in config"),
    ] {
        let refused = put(&mut root, settings, change).await;
        answered(
            &refused,
            StatusCode::BAD_REQUEST,
            &format!("invalid: {locked}"),
        );
    }
    let enabled = put(&mut root, settings, json!({ "enabled": true })).await;
    assert_eq!(enabled.status, StatusCode::NO_CONTENT, "{}", enabled.text());
    assert_eq!(
        root.get(settings).await.json()["enabled"],
        json!({ "value": true, "source": "database" })
    );
}

#[tokio::test]
async fn the_admin_allows_any_port_or_a_list() {
    let corral = Corral::new();
    let mut root = corral.signed_in("root", Role::Admin).await;
    let settings = "/api/admin/settings/reach";
    assert_eq!(
        root.get(settings).await.json(),
        json!({
            "enabled": { "value": false, "source": "database" },
            "maxPerMember": { "value": 1, "source": "database" },
            "ports": { "value": "any", "source": "database" },
        })
    );
    let listed = put(
        &mut root,
        settings,
        json!({ "maxPerMember": 3, "ports": ["8080/tcp", "53/udp"] }),
    )
    .await;
    assert_eq!(listed.status, StatusCode::NO_CONTENT, "{}", listed.text());
    let saved = root.get(settings).await.json();
    assert_eq!(saved["ports"]["value"], json!(["8080/tcp", "53/udp"]));
    assert_eq!(saved["maxPerMember"]["value"], 3);
    for (ports, rule) in [
        (
            json!(["22/tcp"]),
            "invalid: port 22 is the sandbox's SSH port",
        ),
        (
            json!("all"),
            r#"invalid: ports is "any" or a list such as ["8080/tcp"], not "all""#,
        ),
        (json!([]), "invalid: reach.ports lists no port"),
    ] {
        let refused = put(&mut root, settings, json!({ "ports": ports })).await;
        answered(&refused, StatusCode::BAD_REQUEST, rule);
    }
    let any = put(&mut root, settings, json!({ "ports": "any" })).await;
    assert_eq!(any.status, StatusCode::NO_CONTENT, "{}", any.text());
    assert_eq!(root.get(settings).await.json()["ports"]["value"], "any");
}
