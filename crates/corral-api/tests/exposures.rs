use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use corral_api::router;
use corral_api::testing::{Browser, Reply, api, trusting_provider};
use corral_core::app::Configured;
use corral_core::domain::{Email, GroupName, Handle, HomePath, Hostname, Role, TunnelRef};
use corral_core::fakes::{PROVIDER, TunnelCall, World, sandbox_name};
use corral_core::ports::{Allowed, SANDBOX_FILE, UserRepo};
use secrecy::ExposeSecret;
use serde_json::{Value, json};

struct Corral {
    app: Router,
    world: World,
}

impl Corral {
    fn over(world: World) -> Self {
        Self {
            app: router(api(&world), vec![trusting_provider(PROVIDER)]),
            world,
        }
    }

    /// A Corral with a tunnel whose admin, `root`, lets members expose ports.
    async fn exposing() -> (Self, Browser) {
        let corral = Self::over(World::tunnelled());
        let mut root = corral.signed_in("root", Role::Admin).await;
        let public = json!({ "enabled": true });
        let offered = put(&mut root, "/api/admin/settings/public", public).await;
        assert_eq!(offered.status, StatusCode::NO_CONTENT, "{}", offered.text());
        (corral, root)
    }

    async fn signed_in(&self, handle: &str, role: Role) -> Browser {
        self.login(json!({ "subject": handle, "username": handle, "role": role }))
            .await
    }

    /// Signed in with an email address on their account, which "Only me" needs.
    async fn member(&self, handle: &str) -> Browser {
        self.login(json!({
            "subject": handle,
            "username": handle,
            "role": Role::Member,
            "email": format!("{handle}@example.com"),
        }))
        .await
    }

    async fn login(&self, identity: Value) -> Browser {
        let mut browser = Browser::new(&self.app, "192.0.2.10:50000");
        let reply = browser.post("/auth/test/login", identity).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        browser
    }

    /// The token the sandbox's last boot wrote into its home.
    async fn token(&self, handle: &str, name: &str) -> String {
        let owner = self
            .world
            .users
            .by_handle(&Handle::parse(handle).unwrap())
            .await
            .unwrap()
            .unwrap();
        let sandbox = self
            .world
            .sandboxes
            .get(&owner, &sandbox_name(name))
            .await
            .unwrap()
            .sandbox;
        let files = self.world.engine.files_of(&sandbox.id).unwrap();
        let file = &files[&HomePath::parse(SANDBOX_FILE).unwrap()];
        let contents: Value = serde_json::from_slice(file.content.expose_secret()).unwrap();
        contents["token"].as_str().unwrap().to_owned()
    }

    /// A request from inside a sandbox, with `token` as its bearer.
    async fn inside(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Reply {
        let mut request = Request::builder().method(method).uri(path);
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
        let mut browser = Browser::new(&self.app, "198.51.100.7:40000");
        browser.send(request.body(body).unwrap()).await
    }
}

async fn put(browser: &mut Browser, uri: &str, body: Value) -> Reply {
    browser.call("PUT", uri, Some(body)).await
}

async fn delete(browser: &mut Browser, uri: &str) -> Reply {
    browser.call("DELETE", uri, None).await
}

fn port(number: u16, protocol: &str) -> Value {
    json!({ "number": number, "protocol": protocol })
}

fn hostname(number: u16) -> Value {
    json!({ "port": port(number, "tcp"), "kind": "hostname" })
}

fn private(number: u16, protocol: &str) -> Value {
    json!({ "port": port(number, protocol), "kind": "private" })
}

fn ok(reply: &Reply) -> Value {
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    reply.json()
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
async fn a_member_exposes_a_hostname_and_a_private_port_then_unexposes_them() {
    let (corral, _) = Corral::exposing().await;
    let mut adam = corral.member("adam").await;
    assert_eq!(
        adam.get("/api/catalog").await.json()["public"],
        json!({ "offered": true })
    );
    let created = adam.post("/api/sandboxes", json!({ "name": "main" })).await;
    assert_eq!(
        created.json()["exposures"],
        json!({ "ports": [], "privateAddress": null, "needsRestart": false })
    );
    let exposures = "/api/sandboxes/main/exposures";

    let exposed = ok(&put(&mut adam, exposures, hostname(8080)).await);
    let web = json!({
        "port": port(8080, "tcp"),
        "kind": "hostname",
        "hostname": "adam.corral.example",
        "origin": "http",
        "insecure": false,
        "audience": "only-me",
        "share": null,
        "audiencePending": false,
        "pending": false,
        "removing": false,
    });
    assert_eq!(
        exposed["exposures"],
        json!({ "ports": [web], "privateAddress": null, "needsRestart": false })
    );
    let https = json!({
        "port": port(8443, "tcp"),
        "kind": "hostname",
        "origin": "https",
        "insecure": true,
        "audience": "anyone",
    });
    let exposed = ok(&put(&mut adam, exposures, https).await);
    let second = &exposed["exposures"]["ports"][1];
    assert_eq!(
        (&second["origin"], &second["insecure"], &second["audience"]),
        (&json!("https"), &json!(true), &json!("anyone"))
    );
    assert!(
        second["hostname"]
            .as_str()
            .unwrap()
            .ends_with("-adam.corral.example"),
        "{second}"
    );

    let exposed = ok(&put(&mut adam, exposures, private(5432, "tcp")).await);
    let db = json!({
        "port": port(5432, "tcp"),
        "kind": "private",
        "hostname": null,
        "origin": null,
        "insecure": false,
        "audience": null,
        "share": null,
        "audiencePending": false,
        "pending": false,
        "removing": false,
    });
    assert_eq!(exposed["exposures"]["ports"][0], db);
    assert_eq!(exposed["exposures"]["privateAddress"], "10.96.0.1");
    assert_eq!(
        adam.get("/api/sandboxes/main").await.json()["exposures"],
        exposed["exposures"]
    );

    ok(&delete(&mut adam, "/api/sandboxes/main/exposures/8443-tcp").await);
    let unexposed = ok(&delete(&mut adam, "/api/sandboxes/main/exposures/8080-tcp").await);
    assert_eq!(
        unexposed["exposures"],
        json!({ "ports": [db], "privateAddress": "10.96.0.1", "needsRestart": false })
    );
    let unexposed = ok(&delete(&mut adam, "/api/sandboxes/main/exposures/5432-tcp").await);
    assert_eq!(
        unexposed["exposures"],
        json!({ "ports": [], "privateAddress": null, "needsRestart": false })
    );
    let again = delete(&mut adam, "/api/sandboxes/main/exposures/5432-tcp").await;
    answered(
        &again,
        StatusCode::NOT_FOUND,
        "not found: exposed port 5432/tcp",
    );
}

#[tokio::test]
async fn exposing_is_refused_with_the_rule_it_breaks() {
    let corral = Corral::over(World::tunnelled());
    let mut root = corral.signed_in("root", Role::Admin).await;
    let mut adam = corral.member("adam").await;
    let mut bob = corral.signed_in("bob", Role::Member).await;
    adam.post("/api/sandboxes", json!({ "name": "main" })).await;
    bob.post("/api/sandboxes", json!({ "name": "main" })).await;
    let exposures = "/api/sandboxes/main/exposures";

    answered(
        &put(&mut adam, exposures, hostname(8080)).await,
        StatusCode::BAD_REQUEST,
        "invalid: this Corral does not expose sandboxes",
    );
    let one_each = json!({ "enabled": true, "maxPerMember": 1 });
    let offered = put(&mut root, "/api/admin/settings/public", one_each).await;
    assert_eq!(offered.status, StatusCode::NO_CONTENT, "{}", offered.text());
    answered(
        &put(&mut bob, exposures, hostname(8080)).await,
        StatusCode::BAD_REQUEST,
        "invalid: \"Only me\" needs an email address on your account; this one has none",
    );
    ok(&put(&mut adam, exposures, hostname(8080)).await);
    for (body, status, error) in [
        (
            hostname(8080),
            StatusCode::BAD_REQUEST,
            "invalid: port 8080/tcp is already exposed",
        ),
        (
            hostname(3000),
            StatusCode::UNPROCESSABLE_ENTITY,
            "limit reached: you already expose 1 port, the most this Corral allows",
        ),
        (
            json!({ "port": port(53, "udp"), "kind": "private", "audience": "anyone" }),
            StatusCode::BAD_REQUEST,
            "invalid: a private port takes no origin, insecure or audience",
        ),
        (
            json!({ "port": port(3000, "tcp"), "kind": "hostname", "insecure": true }),
            StatusCode::BAD_REQUEST,
            "invalid: insecure is for an https origin",
        ),
    ] {
        answered(&put(&mut adam, exposures, body).await, status, error);
    }
    mentions(
        &put(&mut adam, exposures, hostname(22)).await,
        StatusCode::BAD_REQUEST,
        "port 22 is the sandbox's SSH port",
    );
    mentions(
        &delete(&mut adam, "/api/sandboxes/main/exposures/8080").await,
        StatusCode::BAD_REQUEST,
        "port \"8080\" must be written such as 8080-tcp",
    );
    let missing = put(&mut adam, "/api/sandboxes/nope/exposures", hostname(8080)).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.text());

    let untunnelled = Corral::over(World::with_configured(Configured {
        public_enabled: Some(true),
        ..Configured::default()
    }));
    let mut eve = untunnelled.member("eve").await;
    eve.post("/api/sandboxes", json!({ "name": "main" })).await;
    answered(
        &put(&mut eve, exposures, hostname(8080)).await,
        StatusCode::BAD_REQUEST,
        "invalid: this Corral has no tunnel",
    );
}

#[tokio::test]
async fn the_admin_sets_public_settings_with_config_fields_locked() {
    let corral = Corral::over(World::with_configured(Configured {
        public_max_per_member: Some(2),
        ..Configured::default()
    }));
    let mut root = corral.signed_in("root", Role::Admin).await;
    let settings = "/api/admin/settings/public";
    let defaults = json!([
        "{{ user }}.{{ domain }}",
        "{{ random(16) }}-{{ user }}.{{ domain }}",
    ]);
    assert_eq!(
        root.get(settings).await.json(),
        json!({
            "tunnelAvailable": false,
            "enabled": { "value": false, "source": "database" },
            "maxPerMember": { "value": 2, "source": "config" },
            "templates": { "value": defaults, "source": "database" },
        })
    );
    for (change, error) in [
        (
            json!({ "maxPerMember": 3 }),
            "invalid: public.max_per_member is set in config",
        ),
        (
            json!({ "enabled": true }),
            "invalid: this Corral has no tunnel; set [tunnel] in the config file first",
        ),
        (
            json!({ "templates": ["{{ prot }}.{{ domain }}"] }),
            "invalid: template 1: unknown name \"prot\"",
        ),
    ] {
        answered(
            &put(&mut root, settings, change).await,
            StatusCode::BAD_REQUEST,
            error,
        );
    }
    let saved = put(
        &mut root,
        settings,
        json!({ "templates": ["{{ sandbox }}-{{ user }}.{{ domain }}"] }),
    )
    .await;
    assert_eq!(saved.status, StatusCode::NO_CONTENT, "{}", saved.text());
    assert_eq!(
        root.get(settings).await.json()["templates"],
        json!({ "value": ["{{ sandbox }}-{{ user }}.{{ domain }}"], "source": "database" })
    );
}

#[tokio::test]
async fn the_admin_previews_the_hostname_each_template_gives_a_member_or_themselves() {
    let corral = Corral::over(World::tunnelled());
    let mut root = corral.signed_in("root", Role::Admin).await;
    let mut adam = corral.member("adam").await;
    let preview = "/api/admin/public/preview";
    let templates = [
        "{{ user }}.{{ domain }}",
        "{{ random(16) }}-{{ user }}.{{ domain }}",
        "{{ prot }}.{{ domain }}",
    ];

    let adams = ok(&root
        .post(preview, json!({ "templates": templates, "user": "adam" }))
        .await);
    assert_eq!(
        adams,
        json!({ "previews": [
            {
                "template": templates[0],
                "hostname": "adam.corral.example",
                "refusal": null,
            },
            {
                "template": templates[1],
                "hostname": "q4m8x2k7w9t3r6z1-adam.corral.example",
                "refusal": null,
            },
            {
                "template": templates[2],
                "hostname": null,
                "refusal": "template 3: unknown name \"prot\"",
            },
        ] })
    );
    let own =
        json!({ "templates": ["{{ sandbox }}-{{ port }}-{{ user }}.{{ domain }}"], "user": null });
    assert_eq!(
        ok(&root.post(preview, own.clone()).await)["previews"][0]["hostname"],
        "main-8080-root.corral.example"
    );
    let nine = json!({ "templates": vec![templates[0]; 9], "user": null });
    answered(
        &root.post(preview, nine).await,
        StatusCode::BAD_REQUEST,
        "invalid: a hostname template list holds at most 8 templates",
    );
    let refused = adam.post(preview, own.clone()).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text());

    let untunnelled = Corral::over(World::new());
    let mut root = untunnelled.signed_in("root", Role::Admin).await;
    answered(
        &root.post(preview, own).await,
        StatusCode::CONFLICT,
        "conflict: this Corral has no tunnel",
    );
}

#[tokio::test]
async fn the_admin_gives_a_member_their_own_hostname_templates() {
    let (corral, mut root) = Corral::exposing().await;
    let mut adam = corral.member("adam").await;
    adam.post("/api/sandboxes", json!({ "name": "main" })).await;
    let users = root.get("/api/admin/users").await.json();
    let adams = users
        .as_array()
        .unwrap()
        .iter()
        .find(|user| user["handle"] == "adam")
        .unwrap();
    assert_eq!(adams["hostnameTemplates"], Value::Null);
    let templates = format!(
        "/api/admin/users/{}/hostname-templates",
        adams["id"].as_str().unwrap()
    );

    answered(
        &put(
            &mut root,
            &templates,
            json!({ "templates": ["{{ prot }}"] }),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "invalid: template 1: unknown name \"prot\"",
    );
    let own = json!(["{{ sandbox }}.{{ domain }}"]);
    let set = ok(&put(&mut root, &templates, json!({ "templates": own })).await);
    assert_eq!(
        (&set["handle"], &set["hostnameTemplates"]),
        (&json!("adam"), &own)
    );
    let exposed = ok(&put(&mut adam, "/api/sandboxes/main/exposures", hostname(8080)).await);
    assert_eq!(
        exposed["exposures"]["ports"][0]["hostname"],
        "main.corral.example"
    );

    let cleared = ok(&put(&mut root, &templates, json!({ "templates": null })).await);
    assert_eq!(cleared["hostnameTemplates"], Value::Null);
    let exposed = ok(&put(&mut adam, "/api/sandboxes/main/exposures", hostname(3000)).await);
    assert_eq!(
        exposed["exposures"]["ports"][0]["hostname"],
        "adam.corral.example"
    );
    let nobody = put(
        &mut root,
        "/api/admin/users/00000000-0000-0000-0000-000000000000/hostname-templates",
        json!({ "templates": null }),
    )
    .await;
    assert_eq!(nobody.status, StatusCode::NOT_FOUND, "{}", nobody.text());
}

#[tokio::test]
async fn the_connector_gets_the_token_only_with_its_sandboxs_own_token() {
    let (corral, _) = Corral::exposing().await;
    let mut adam = corral.member("adam").await;
    let mut eve = corral.member("eve").await;
    adam.post("/api/sandboxes", json!({ "name": "main" })).await;
    eve.post("/api/sandboxes", json!({ "name": "main" })).await;
    ok(&put(&mut adam, "/api/sandboxes/main/exposures", hostname(8080)).await);
    ok(&put(
        &mut adam,
        "/api/sandboxes/main/exposures",
        private(53, "udp"),
    )
    .await);
    let (adams, eves) = (
        corral.token("adam", "main").await,
        corral.token("eve", "main").await,
    );
    let connector = "/api/sandbox/connector";

    let answer = ok(&corral.inside("GET", connector, Some(&adams), None).await);
    assert_eq!(
        answer,
        json!({ "token": "token-of-tunnel-1", "privateAddress": "10.96.0.1", "ingressVersion": 1 })
    );
    let theirs = ok(&corral.inside("GET", connector, Some(&eves), None).await);
    assert_eq!(
        theirs,
        json!({ "token": null, "privateAddress": null, "ingressVersion": 0 })
    );
    let refused = json!({ "error": "not the token of a running sandbox" });
    for presented in [None, Some("corral_sbx_nope")] {
        let reply = corral.inside("GET", connector, presented, None).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{presented:?}");
        assert_eq!(reply.json(), refused);
    }
    let session = adam.get(connector).await;
    assert_eq!(
        session.status,
        StatusCode::UNAUTHORIZED,
        "a session is not a token"
    );
    for seen in [
        adam.get("/api/sandboxes/main").await,
        adam.get("/api/sandboxes").await,
    ] {
        assert!(!seen.text().contains("token-of-tunnel"), "{}", seen.text());
    }
}

#[tokio::test]
async fn a_sandbox_exposes_and_unexposes_its_own_ports() {
    let (corral, _) = Corral::exposing().await;
    let mut adam = corral.member("adam").await;
    adam.post("/api/sandboxes", json!({ "name": "main" })).await;
    let token = corral.token("adam", "main").await;

    let exposed = corral
        .inside(
            "POST",
            "/api/sandbox/expose",
            Some(&token),
            Some(hostname(8080)),
        )
        .await;
    let exposed = ok(&exposed);
    assert_eq!(exposed["name"], "main");
    assert_eq!(
        exposed["exposures"]["ports"][0]["hostname"],
        "adam.corral.example"
    );
    let twice = corral
        .inside(
            "POST",
            "/api/sandbox/expose",
            Some(&token),
            Some(hostname(8080)),
        )
        .await;
    answered(
        &twice,
        StatusCode::BAD_REQUEST,
        "invalid: port 8080/tcp is already exposed",
    );
    let unexposed = corral
        .inside("DELETE", "/api/sandbox/expose/8080-tcp", Some(&token), None)
        .await;
    assert_eq!(
        ok(&unexposed)["exposures"],
        json!({ "ports": [], "privateAddress": null, "needsRestart": false })
    );
    assert_eq!(
        adam.get("/api/sandboxes/main").await.json()["exposures"],
        json!({ "ports": [], "privateAddress": null, "needsRestart": false })
    );
}

#[tokio::test]
async fn a_sandbox_started_before_public_reach_was_on_says_a_restart_applies_it() {
    let corral = Corral::over(World::tunnelled());
    let mut root = corral.signed_in("root", Role::Admin).await;
    let mut adam = corral.member("adam").await;
    for name in ["main", "dev"] {
        let created = adam.post("/api/sandboxes", json!({ "name": name })).await;
        assert_eq!(created.json()["exposures"]["needsRestart"], false, "{name}");
    }
    let on = json!({ "enabled": true });
    let offered = put(&mut root, "/api/admin/settings/public", on).await;
    assert_eq!(offered.status, StatusCode::NO_CONTENT, "{}", offered.text());
    let needs_restart = async |adam: &mut Browser, name: &str| {
        let sandbox = adam.get(&format!("/api/sandboxes/{name}")).await.json();
        sandbox["exposures"]["needsRestart"].clone()
    };
    assert_eq!(needs_restart(&mut adam, "main").await, true);
    assert_eq!(needs_restart(&mut adam, "dev").await, true);
    let exposed = ok(&put(&mut adam, "/api/sandboxes/main/exposures", hostname(8080)).await);
    assert_eq!(exposed["exposures"]["needsRestart"], true);

    let restarted = adam.call("POST", "/api/sandboxes/dev/restart", None).await;
    assert_eq!(restarted.status, StatusCode::NO_CONTENT);
    assert_eq!(needs_restart(&mut adam, "dev").await, false);
    let slept = adam.call("POST", "/api/sandboxes/main/sleep", None).await;
    assert_eq!(slept.status, StatusCode::NO_CONTENT);
    assert_eq!(
        needs_restart(&mut adam, "main").await,
        false,
        "asleep, its wake applies it"
    );
    let woken = adam.call("POST", "/api/sandboxes/main/wake", None).await;
    assert_eq!(woken.json(), json!({ "ready": true }));
    assert_eq!(needs_restart(&mut adam, "main").await, false);

    let created = adam
        .post("/api/sandboxes", json!({ "name": "later" }))
        .await;
    assert_eq!(created.json()["exposures"]["needsRestart"], false);
}

#[tokio::test]
async fn a_port_being_removed_says_so_apart_from_one_being_set_up() {
    let (corral, _) = Corral::exposing().await;
    let mut adam = corral.member("adam").await;
    for name in ["main", "dev"] {
        adam.post("/api/sandboxes", json!({ "name": name })).await;
    }
    let first = |sandbox: &Value| {
        let exposed = &sandbox["exposures"]["ports"][0];
        (exposed["pending"].clone(), exposed["removing"].clone())
    };
    let exposed = ok(&put(&mut adam, "/api/sandboxes/main/exposures", hostname(8080)).await);
    assert_eq!(first(&exposed), (json!(false), json!(false)));

    corral.world.tunnels.fail_next_unpublish();
    let failed = delete(&mut adam, "/api/sandboxes/main/exposures/8080-tcp").await;
    assert_eq!(failed.status, StatusCode::INTERNAL_SERVER_ERROR);
    let main = adam.get("/api/sandboxes/main").await.json();
    assert_eq!(first(&main), (json!(true), json!(true)));

    corral.world.tunnels.fail_next_call();
    let failed = put(&mut adam, "/api/sandboxes/dev/exposures", hostname(3000)).await;
    assert_eq!(failed.status, StatusCode::INTERNAL_SERVER_ERROR);
    let dev = adam.get("/api/sandboxes/dev").await.json();
    assert_eq!(first(&dev), (json!(true), json!(false)));
}

#[tokio::test]
async fn an_audience_change_not_yet_published_says_so_until_a_settle_publishes_it() {
    let (corral, _) = Corral::exposing().await;
    let mut adam = corral.member("adam").await;
    adam.post("/api/sandboxes", json!({ "name": "main" })).await;
    let audience = |sandbox: &Value| {
        let web = &sandbox["exposures"]["ports"][0];
        (web["audience"].clone(), web["audiencePending"].clone())
    };
    let exposed = ok(&put(&mut adam, "/api/sandboxes/main/exposures", hostname(8080)).await);
    assert_eq!(audience(&exposed), (json!("only-me"), json!(false)));

    corral.world.tunnels.fail_next_call();
    let failed = put(
        &mut adam,
        "/api/sandboxes/main/exposures/8080-tcp/audience",
        json!({ "audience": "anyone" }),
    )
    .await;
    assert_eq!(failed.status, StatusCode::INTERNAL_SERVER_ERROR);
    let main = adam.get("/api/sandboxes/main").await.json();
    assert_eq!(audience(&main), (json!("anyone"), json!(true)));

    corral.world.sandboxes.settle_all().await;
    let main = adam.get("/api/sandboxes/main").await.json();
    assert_eq!(audience(&main), (json!("anyone"), json!(false)));
}

fn email(address: &str) -> Email {
    Email::parse(address).unwrap()
}

/// The calls made to the tunnels since `before` of them were.
fn tunnel_calls_since(corral: &Corral, before: usize) -> Vec<TunnelCall> {
    corral.world.tunnels.calls()[before..].to_vec()
}

fn sharing(emails: &[&str], groups: &[&str], members: &[&str]) -> Value {
    json!({ "emails": emails, "groups": groups, "members": members })
}

#[tokio::test]
async fn a_member_changes_the_audience_of_a_hostname_in_place_and_shares_it() {
    let (corral, _) = Corral::exposing().await;
    corral.world.tunnels.set_takes_groups(true);
    let mut adam = corral.member("adam").await;
    corral.member("eve").await;
    adam.post("/api/sandboxes", json!({ "name": "main" })).await;
    let exposed = ok(&put(&mut adam, "/api/sandboxes/main/exposures", hostname(8080)).await);
    let web = exposed["exposures"]["ports"][0].clone();
    assert_eq!(
        (&web["audience"], &web["share"]),
        (&json!("only-me"), &Value::Null)
    );
    let host = Hostname::parse(web["hostname"].as_str().unwrap()).unwrap();
    let tunnel = TunnelRef {
        id: "tunnel-1".to_owned(),
    };
    let shared = sharing(&["bob@example.com"], &["family"], &["eve"]);

    for (change, allowed, application) in [
        (json!({ "audience": "anyone" }), Allowed::Everyone, None),
        (
            json!({ "audience": "people", "share": shared }),
            Allowed::Some {
                emails: vec![
                    email("adam@example.com"),
                    email("bob@example.com"),
                    email("eve@example.com"),
                ],
                groups: vec![GroupName::parse("family").unwrap()],
            },
            Some("app-2"),
        ),
        (
            json!({ "audience": "only-me" }),
            Allowed::Owner(email("adam@example.com")),
            Some("app-2"),
        ),
    ] {
        let calls = corral.world.tunnels.calls().len();
        let changed = put(
            &mut adam,
            "/api/sandboxes/main/exposures/8080-tcp/audience",
            change.clone(),
        )
        .await;
        let mut expected = web.clone();
        expected["audience"] = change["audience"].clone();
        expected["share"] = change.get("share").cloned().unwrap_or(Value::Null);
        assert_eq!(ok(&changed)["exposures"]["ports"][0], expected);
        assert_eq!(
            tunnel_calls_since(&corral, calls),
            [TunnelCall::Publish(tunnel.clone(), host.clone(), allowed)],
            "{change}"
        );
        assert_eq!(
            corral
                .world
                .tunnels
                .application(&host)
                .map(|application| application.id),
            application.map(str::to_owned),
            "{change}"
        );
    }
}

#[tokio::test]
async fn an_audience_is_refused_with_the_rule_it_breaks_before_anything_is_stored() {
    let (corral, _) = Corral::exposing().await;
    let mut adam = corral.member("adam").await;
    corral.signed_in("bob", Role::Member).await;
    adam.post("/api/sandboxes", json!({ "name": "main" })).await;
    let exposures = "/api/sandboxes/main/exposures";
    ok(&put(&mut adam, exposures, hostname(8080)).await);
    ok(&put(&mut adam, exposures, private(5432, "tcp")).await);
    let before = adam.get("/api/sandboxes/main").await.json();
    let calls = corral.world.tunnels.calls().len();
    let audience = "/api/sandboxes/main/exposures/8080-tcp/audience";
    let people = |share: Value| json!({ "audience": "people", "share": share });
    let nobody = "invalid: sharing a hostname needs an email address, a group or a member";

    for (change, error) in [
        (
            people(sharing(&[], &[], &["bob"])),
            "invalid: bob has no email address on their account",
        ),
        (
            people(sharing(&[], &[], &["alice"])),
            "invalid: no member is called alice",
        ),
        (
            people(sharing(&[], &["family"], &[])),
            "invalid: [tunnel] access.allowed_identity_providers is needed for groups",
        ),
        (
            people(sharing(&["bob"], &[], &[])),
            "invalid: email address \"bob\" must be a name, one @ and a domain, without spaces, \
             at most 254 characters",
        ),
        (people(sharing(&[], &[], &[])), nobody),
        (json!({ "audience": "people" }), nobody),
        (
            json!({ "audience": "anyone", "share": sharing(&["bob@example.com"], &[], &[]) }),
            "invalid: only the \"people\" audience takes a share",
        ),
    ] {
        let refused = put(&mut adam, audience, change.clone()).await;
        answered(&refused, StatusCode::BAD_REQUEST, error);
    }
    answered(
        &put(
            &mut adam,
            "/api/sandboxes/main/exposures/5432-tcp/audience",
            json!({ "audience": "anyone" }),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "invalid: a private address has no audience",
    );
    answered(
        &put(
            &mut adam,
            "/api/sandboxes/main/exposures/9000-tcp/audience",
            json!({ "audience": "anyone" }),
        )
        .await,
        StatusCode::NOT_FOUND,
        "not found: exposed port 9000/tcp",
    );
    let first = json!({
        "port": port(3000, "tcp"),
        "kind": "hostname",
        "audience": "people",
        "share": sharing(&[], &[], &["bob"]),
    });
    answered(
        &put(&mut adam, exposures, first).await,
        StatusCode::BAD_REQUEST,
        "invalid: bob has no email address on their account",
    );
    let private_share = json!({
        "port": port(53, "udp"),
        "kind": "private",
        "share": sharing(&["bob@example.com"], &[], &[]),
    });
    answered(
        &put(&mut adam, exposures, private_share).await,
        StatusCode::BAD_REQUEST,
        "invalid: a private port takes no origin, insecure or audience",
    );
    assert_eq!(
        adam.get("/api/sandboxes/main").await.json(),
        before,
        "a refusal stores nothing"
    );
    assert_eq!(tunnel_calls_since(&corral, calls), []);
}

#[tokio::test]
async fn an_audience_shared_with_its_owner_lets_them_in_once() {
    let (corral, _) = Corral::exposing().await;
    let mut adam = corral.member("adam").await;
    adam.post("/api/sandboxes", json!({ "name": "main" })).await;
    let exposed = ok(&put(&mut adam, "/api/sandboxes/main/exposures", hostname(8080)).await);
    let host = exposed["exposures"]["ports"][0]["hostname"]
        .as_str()
        .unwrap();
    let calls = corral.world.tunnels.calls().len();

    let own = sharing(&["adam@example.com"], &[], &["adam"]);
    let change = json!({ "audience": "people", "share": own });
    let shared = put(
        &mut adam,
        "/api/sandboxes/main/exposures/8080-tcp/audience",
        change,
    )
    .await;
    assert_eq!(ok(&shared)["exposures"]["ports"][0]["share"], own);
    assert_eq!(
        tunnel_calls_since(&corral, calls),
        [TunnelCall::Publish(
            TunnelRef {
                id: "tunnel-1".to_owned()
            },
            Hostname::parse(host).unwrap(),
            Allowed::Some {
                emails: vec![email("adam@example.com")],
                groups: Vec::new(),
            }
        )]
    );
}

#[tokio::test]
async fn a_sandbox_shares_its_own_hostname_then_changes_its_audience() {
    let (corral, _) = Corral::exposing().await;
    let mut adam = corral.member("adam").await;
    adam.post("/api/sandboxes", json!({ "name": "main" })).await;
    let token = corral.token("adam", "main").await;
    let shared = sharing(&["bob@example.com"], &[], &[]);
    let first = json!({
        "port": port(8080, "tcp"),
        "kind": "hostname",
        "audience": "people",
        "share": shared,
    });

    let exposed = corral
        .inside("POST", "/api/sandbox/expose", Some(&token), Some(first))
        .await;
    let web = &ok(&exposed)["exposures"]["ports"][0];
    assert_eq!(
        (&web["audience"], &web["share"]),
        (&json!("people"), &shared)
    );
    let audience = "/api/sandbox/expose/8080-tcp/audience";
    let anyone = json!({ "audience": "anyone" });
    let changed = corral
        .inside("PUT", audience, Some(&token), Some(anyone.clone()))
        .await;
    let web = &ok(&changed)["exposures"]["ports"][0];
    assert_eq!(
        (&web["audience"], &web["share"]),
        (&json!("anyone"), &Value::Null)
    );
    let refused = corral.inside("PUT", audience, None, Some(anyone)).await;
    assert_eq!(
        refused.status,
        StatusCode::UNAUTHORIZED,
        "{}",
        refused.text()
    );
}
