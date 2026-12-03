use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use corral_core::Error;
use corral_core::domain::{Email, GroupName, Hostname, TunnelRef};
use corral_core::ports::{Allowed, Ingress, Tunnels};
use corral_tunnel_cloudflare::{AccessConfig, CloudflareConfig, CloudflareTunnels};
use secrecy::SecretString;
use serde_json::{Value, json};
use url::Url;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockBuilder, MockServer, ResponseTemplate};

const TOKEN: &str = "cf-api-token-Zx81";
const TUNNEL: &str = "c1744f8b-faa1-48a4-9e5c-02ac921467fa";
const OTHER_TUNNEL: &str = "9d2f4a61-3b8e-4c0d-b5a7-e1f2c3d4b5a6";
const NAME: &str = "corral-6f1c2e0a-9b1d-4c8e-a7f3-2d5b8e9c0a11";
const HOSTNAME: &str = "adam.corral.example";
const EMAIL: &str = "adam@example.com";
const ADDRESS: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 5);
const VOIDAUTH: &str = "5e1f0c2a-7d3b-4e9a-8c61-0b2d4f6a8e13";
const GITHUB: &str = "a3c9e7b1-2f4d-4a68-9e0c-71d5b3f8c246";

async fn cloudflare() -> (MockServer, CloudflareTunnels) {
    cloudflare_with(AccessConfig::default()).await
}

/// Cloudflare, whose Access applications offer the login methods `access` names.
async fn cloudflare_with(access: AccessConfig) -> (MockServer, CloudflareTunnels) {
    let server = MockServer::start().await;
    let config = CloudflareConfig {
        api_token_env: "CORRAL_CLOUDFLARE_API_TOKEN".to_owned(),
        account_id: "acc-1".to_owned(),
        zone_id: "zone-1".to_owned(),
        domain: "corral.example".to_owned(),
        access,
        base_url: Url::parse(&format!("{}/client/v4", server.uri())).unwrap(),
    };
    let tunnels = CloudflareTunnels::new(config, SecretString::from(TOKEN)).unwrap();
    (server, tunnels)
}

fn login_methods(providers: &[&str], instant_auth: Option<bool>) -> AccessConfig {
    AccessConfig {
        allowed_identity_providers: providers.iter().map(|&id| id.to_owned()).collect(),
        instant_auth,
    }
}

fn email(address: &str) -> Email {
    Email::parse(address).unwrap()
}

fn only_me() -> Allowed {
    Allowed::Owner(email(EMAIL))
}

fn people(emails: &[&str], groups: &[&str]) -> Allowed {
    Allowed::Some {
        emails: emails.iter().map(|&address| self::email(address)).collect(),
        groups: groups
            .iter()
            .map(|&group| GroupName::parse(group).unwrap())
            .collect(),
    }
}

/// What Cloudflare received other than lookups: each write's method, path and body.
async fn writes(server: &MockServer) -> Vec<(String, Value)> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.method.as_str() != "GET")
        .map(|request| {
            let at = request.url.path().trim_start_matches("/client/v4");
            let body = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
            (format!("{} {at}", request.method), body)
        })
        .collect()
}

/// A write to Cloudflare as `writes` lists it.
fn write(call: &str, body: Value) -> (String, Value) {
    (call.to_owned(), body)
}

/// An application for HOSTNAME as Corral makes or updates it.
fn application(providers: &[&str], instant_auth: bool) -> Value {
    let mut application = json!({
        "name": HOSTNAME,
        "domain": HOSTNAME,
        "type": "self_hosted",
        "session_duration": "24h",
        "auto_redirect_to_identity": instant_auth,
    });
    if !providers.is_empty() {
        application["allowed_idps"] = json!(providers);
    }
    application
}

fn policy(name: &str, include: &Value) -> Value {
    json!({"name": name, "decision": "allow", "include": include})
}

fn only_me_policy() -> Value {
    policy("Only me", &json!([{"email": {"email": EMAIL}}]))
}

/// Every write succeeds, and one that makes something makes `made`.
async fn writes_succeed(server: &MockServer, made: &str) {
    for verb in ["POST", "PUT", "DELETE"] {
        Mock::given(method(verb))
            .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
            .respond_with(answer(json!({"id": made})))
            .mount(server)
            .await;
    }
}

/// Cloudflare holding HOSTNAME's record, its application `app` and that application's policy
/// `policy`, each when some, where every write succeeds and a new application is `made`.
async fn holding(server: &MockServer, app: Option<&str>, policy: Option<&str>, made: &str) {
    existing_record(server).await;
    application_listed(server, app).await;
    policies_listed(server, app.unwrap_or(made), policy).await;
    writes_succeed(server, made).await;
}

/// Cloudflare holding nothing for HOSTNAME, where the record is made, every write succeeds and a
/// new application is `made`.
async fn nothing_held(server: &MockServer, made: &str) {
    no_record(server).await;
    record_is_made(server).await;
    application_listed(server, None).await;
    policies_listed(server, made, None).await;
    writes_succeed(server, made).await;
}

/// The lookup of HOSTNAME's application, answering the application `id`, or none.
async fn application_listed(server: &MockServer, id: Option<&str>) {
    let listed = id.map_or(
        json!([]),
        |id| json!([{"id": id, "name": HOSTNAME, "domain": HOSTNAME, "type": "self_hosted"}]),
    );
    api("GET", "/accounts/acc-1/access/apps")
        .and(query_param("domain", HOSTNAME))
        .and(query_param("exact", "true"))
        .respond_with(answer(listed))
        .mount(server)
        .await;
}

/// The lookup of the application `app`'s policies, answering the policy `id`, or none.
async fn policies_listed(server: &MockServer, app: &str, id: Option<&str>) {
    let listed = id.map_or(json!([]), |id| json!([{"id": id, "name": "Only me"}]));
    api(
        "GET",
        &format!("/accounts/acc-1/access/apps/{app}/policies"),
    )
    .respond_with(answer(listed))
    .mount(server)
    .await;
}

/// A request to Cloudflare's API that carries the API token.
fn api(verb: &str, at: &str) -> MockBuilder {
    Mock::given(method(verb))
        .and(path(format!("/client/v4{at}")))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
}

fn answer(result: Value) -> ResponseTemplate {
    let mut envelope = json!({"success": true, "errors": [], "messages": []});
    envelope["result"] = result;
    ResponseTemplate::new(200).set_body_json(envelope)
}

fn failure(status: u16, code: u32, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "success": false,
        "errors": [{"code": code, "message": message}],
        "messages": [],
        "result": null,
    }))
}

fn rate_limited(retry_after: &str) -> ResponseTemplate {
    failure(
        429,
        971,
        "Please wait and consider throttling your request speed",
    )
    .insert_header("Retry-After", retry_after)
}

async fn calls(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| {
            let at = request.url.path().trim_start_matches("/client/v4");
            format!("{} {at}", request.method)
        })
        .collect()
}

fn tunnel() -> TunnelRef {
    TunnelRef {
        id: TUNNEL.to_owned(),
    }
}

fn hostname(name: &str) -> Hostname {
    Hostname::parse(name).unwrap()
}

async fn no_record(server: &MockServer) {
    api("GET", "/zones/zone-1/dns_records")
        .and(query_param("name", HOSTNAME))
        .respond_with(answer(json!([])))
        .mount(server)
        .await;
}

async fn record_is_made(server: &MockServer) {
    api("POST", "/zones/zone-1/dns_records")
        .and(body_json(json!({
            "type": "CNAME",
            "proxied": true,
            "name": HOSTNAME,
            "content": format!("{TUNNEL}.cfargotunnel.com"),
        })))
        .respond_with(answer(json!({"id": "record-1", "name": HOSTNAME})))
        .expect(1)
        .mount(server)
        .await;
}

async fn record_pointing_at(server: &MockServer, kind: &str, content: &str) {
    api("GET", "/zones/zone-1/dns_records")
        .and(query_param("name", HOSTNAME))
        .respond_with(answer(json!([{
            "id": "record-1",
            "type": kind,
            "name": HOSTNAME,
            "content": content,
        }])))
        .mount(server)
        .await;
}

async fn existing_record(server: &MockServer) {
    record_pointing_at(server, "CNAME", &format!("{TUNNEL}.cfargotunnel.com")).await;
}

async fn route_through(server: &MockServer, tunnel_id: &str) {
    api("GET", "/accounts/acc-1/teamnet/routes")
        .and(query_param("network_subset", "100.64.0.5/32"))
        .and(query_param("is_deleted", "false"))
        .respond_with(answer(json!([{
            "id": "route-1",
            "network": "100.64.0.5/32",
            "tunnel_id": tunnel_id,
        }])))
        .mount(server)
        .await;
}

/// The lookup of the tunnel by its id among the tunnels not deleted, answering `listed`.
async fn tunnel_listed(server: &MockServer, listed: Value) {
    api("GET", "/accounts/acc-1/cfd_tunnel")
        .and(query_param("uuid", TUNNEL))
        .and(query_param("is_deleted", "false"))
        .respond_with(answer(listed))
        .mount(server)
        .await;
}

#[tokio::test]
async fn create_makes_a_remotely_managed_tunnel_and_answers_its_token() {
    let (server, tunnels) = cloudflare().await;
    api("GET", "/accounts/acc-1/cfd_tunnel")
        .and(query_param("name", NAME))
        .and(query_param("is_deleted", "false"))
        .respond_with(answer(json!([])))
        .expect(1)
        .mount(&server)
        .await;
    api("POST", "/accounts/acc-1/cfd_tunnel")
        .and(body_json(json!({"name": NAME, "config_src": "cloudflare"})))
        .respond_with(answer(
            json!({"id": TUNNEL, "name": NAME, "token": "eyJ-tunnel-token"}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    api("GET", &format!("/accounts/acc-1/cfd_tunnel/{TUNNEL}/token"))
        .respond_with(answer(json!("eyJ-tunnel-token")))
        .mount(&server)
        .await;

    let (made, token) = tunnels.create(NAME).await.unwrap();
    assert_eq!(made, tunnel());
    assert_eq!(token.expose(), "eyJ-tunnel-token");
}

#[tokio::test]
async fn create_finds_the_tunnel_by_name_and_makes_no_second_one() {
    let (server, tunnels) = cloudflare().await;
    api("GET", "/accounts/acc-1/cfd_tunnel")
        .and(query_param("name", NAME))
        .and(query_param("is_deleted", "false"))
        .respond_with(answer(json!([{"id": TUNNEL, "name": NAME}])))
        .mount(&server)
        .await;
    api("POST", "/accounts/acc-1/cfd_tunnel")
        .respond_with(answer(json!({"id": "a-second-tunnel", "name": NAME})))
        .expect(0)
        .mount(&server)
        .await;
    api("GET", &format!("/accounts/acc-1/cfd_tunnel/{TUNNEL}/token"))
        .respond_with(answer(json!("eyJ-tunnel-token")))
        .expect(1)
        .mount(&server)
        .await;

    let (found, token) = tunnels.create(NAME).await.unwrap();
    assert_eq!(found, tunnel());
    assert_eq!(token.expose(), "eyJ-tunnel-token");
}

#[tokio::test]
async fn set_ingress_puts_each_rule_with_its_certificate_check_then_the_404_catch_all() {
    let (server, tunnels) = cloudflare().await;
    let configurations = format!("/accounts/acc-1/cfd_tunnel/{TUNNEL}/configurations");
    api("PUT", &configurations)
        .and(body_json(json!({"config": {"ingress": [
            {"hostname": "adam.corral.example", "service": "http://localhost:8080", "originRequest": {}},
            {"hostname": "vault-adam.corral.example", "service": "https://localhost:8443", "originRequest": {"noTLSVerify": true}},
            {"hostname": "docs-adam.corral.example", "service": "https://localhost:9443", "originRequest": {"originServerName": "docs-adam.corral.example"}},
            {"service": "http_status:404"},
        ]}})))
        .respond_with(answer(json!({"version": 3})))
        .expect(1)
        .mount(&server)
        .await;
    api("PUT", &configurations)
        .and(body_json(
            json!({"config": {"ingress": [{"service": "http_status:404"}]}}),
        ))
        .respond_with(answer(json!({"version": 4})))
        .expect(1)
        .mount(&server)
        .await;

    let rule = |name: &str, service: &str, insecure: bool| Ingress {
        hostname: hostname(name),
        service: service.to_owned(),
        insecure,
    };
    tunnels
        .set_ingress(
            &tunnel(),
            &[
                rule("adam.corral.example", "http://localhost:8080", false),
                rule("vault-adam.corral.example", "https://localhost:8443", true),
                rule("docs-adam.corral.example", "https://localhost:9443", false),
            ],
        )
        .await
        .unwrap();
    tunnels.set_ingress(&tunnel(), &[]).await.unwrap();
}

#[tokio::test]
async fn publish_for_only_me_makes_the_record_the_application_and_one_policy_with_the_email() {
    let (server, tunnels) = cloudflare().await;
    nothing_held(&server, "app-1").await;

    tunnels
        .publish(&tunnel(), &hostname(HOSTNAME), &only_me())
        .await
        .unwrap();
    assert_eq!(
        writes(&server).await[1..],
        [
            write("POST /accounts/acc-1/access/apps", application(&[], false)),
            write(
                "POST /accounts/acc-1/access/apps/app-1/policies",
                only_me_policy()
            ),
        ]
    );
}

#[tokio::test]
async fn publish_finds_the_record_and_the_application_and_makes_no_second_ones() {
    let (server, tunnels) = cloudflare().await;
    holding(&server, Some("app-1"), Some("policy-1"), "app-2").await;

    tunnels
        .publish(&tunnel(), &hostname(HOSTNAME), &only_me())
        .await
        .unwrap();
    assert_eq!(
        writes(&server).await,
        [
            write(
                "PUT /accounts/acc-1/access/apps/app-1",
                application(&[], false)
            ),
            write(
                "PUT /accounts/acc-1/access/apps/app-1/policies/policy-1",
                only_me_policy()
            ),
        ]
    );
}

#[tokio::test]
async fn publish_gives_an_application_left_without_a_policy_its_policy() {
    let (server, tunnels) = cloudflare().await;
    holding(&server, Some("app-1"), None, "app-2").await;

    tunnels
        .publish(&tunnel(), &hostname(HOSTNAME), &only_me())
        .await
        .unwrap();
    assert_eq!(
        writes(&server).await[1..],
        [write(
            "POST /accounts/acc-1/access/apps/app-1/policies",
            only_me_policy()
        )]
    );
}

#[tokio::test]
async fn publish_for_anyone_makes_the_record_and_no_application() {
    let (server, tunnels) = cloudflare().await;
    nothing_held(&server, "app-1").await;

    tunnels
        .publish(&tunnel(), &hostname(HOSTNAME), &Allowed::Everyone)
        .await
        .unwrap();
    let writes = writes(&server).await;
    assert!(
        writes.iter().all(|(call, _)| !call.contains("/access/")),
        "{writes:?}"
    );
}

#[tokio::test]
async fn publish_for_anyone_deletes_the_hostname_s_application_and_keeps_its_record() {
    let (server, tunnels) = cloudflare().await;
    holding(&server, Some("app-1"), Some("policy-1"), "app-2").await;

    tunnels
        .publish(&tunnel(), &hostname(HOSTNAME), &Allowed::Everyone)
        .await
        .unwrap();
    assert_eq!(
        writes(&server).await,
        [write(
            "DELETE /accounts/acc-1/access/apps/app-1",
            Value::Null
        )]
    );
}

#[tokio::test]
async fn a_hostname_goes_from_only_me_to_anyone_to_people_and_back_keeping_its_record() {
    let (server, tunnels) = cloudflare_with(login_methods(&[VOIDAUTH], None)).await;
    let (tunnel, hostname) = (tunnel(), hostname(HOSTNAME));
    let with_login_method = application(&[VOIDAUTH], true);

    nothing_held(&server, "app-1").await;
    tunnels
        .publish(&tunnel, &hostname, &only_me())
        .await
        .unwrap();
    assert_eq!(
        writes(&server).await[1..],
        [
            write(
                "POST /accounts/acc-1/access/apps",
                with_login_method.clone()
            ),
            write(
                "POST /accounts/acc-1/access/apps/app-1/policies",
                only_me_policy()
            ),
        ],
        "only me"
    );

    server.reset().await;
    holding(&server, Some("app-1"), Some("policy-1"), "app-2").await;
    tunnels
        .publish(&tunnel, &hostname, &Allowed::Everyone)
        .await
        .unwrap();
    assert_eq!(
        writes(&server).await,
        [write(
            "DELETE /accounts/acc-1/access/apps/app-1",
            Value::Null
        )],
        "anyone"
    );

    server.reset().await;
    holding(&server, None, None, "app-2").await;
    let family = people(&[EMAIL, "bob@example.com"], &["family"]);
    tunnels.publish(&tunnel, &hostname, &family).await.unwrap();
    let family_policy = policy(
        "People",
        &json!([
            {"email": {"email": EMAIL}},
            {"email": {"email": "bob@example.com"}},
            {"oidc": {"identity_provider_id": VOIDAUTH, "claim_name": "groups", "claim_value": "family"}},
        ]),
    );
    assert_eq!(
        writes(&server).await,
        [
            write(
                "POST /accounts/acc-1/access/apps",
                with_login_method.clone()
            ),
            write(
                "POST /accounts/acc-1/access/apps/app-2/policies",
                family_policy
            ),
        ],
        "people"
    );

    server.reset().await;
    holding(&server, Some("app-2"), Some("policy-2"), "app-3").await;
    tunnels
        .publish(&tunnel, &hostname, &only_me())
        .await
        .unwrap();
    assert_eq!(
        writes(&server).await,
        [
            write("PUT /accounts/acc-1/access/apps/app-2", with_login_method),
            write(
                "PUT /accounts/acc-1/access/apps/app-2/policies/policy-2",
                only_me_policy()
            ),
        ],
        "only me again, in place"
    );
}

#[tokio::test]
async fn a_new_application_offers_the_login_methods_with_instant_auth_for_a_single_one() {
    for (providers, instant_auth, redirects) in [
        (&[][..], None, false),
        (&[VOIDAUTH][..], None, true),
        (&[VOIDAUTH][..], Some(false), false),
        (&[VOIDAUTH, GITHUB][..], None, false),
    ] {
        let (server, tunnels) = cloudflare_with(login_methods(providers, instant_auth)).await;
        holding(&server, None, None, "app-1").await;

        tunnels
            .publish(&tunnel(), &hostname(HOSTNAME), &only_me())
            .await
            .unwrap();
        assert_eq!(
            writes(&server).await[0],
            write(
                "POST /accounts/acc-1/access/apps",
                application(providers, redirects)
            ),
            "{providers:?} {instant_auth:?}"
        );
    }
}

#[tokio::test]
async fn an_application_made_before_the_login_methods_gets_them_in_place() {
    let (server, tunnels) = cloudflare_with(login_methods(&[VOIDAUTH], None)).await;
    holding(&server, Some("app-1"), Some("policy-1"), "app-2").await;

    tunnels
        .publish(&tunnel(), &hostname(HOSTNAME), &only_me())
        .await
        .unwrap();
    assert_eq!(
        writes(&server).await,
        [
            write(
                "PUT /accounts/acc-1/access/apps/app-1",
                application(&[VOIDAUTH], true)
            ),
            write(
                "PUT /accounts/acc-1/access/apps/app-1/policies/policy-1",
                only_me_policy()
            ),
        ]
    );
}

#[tokio::test]
async fn people_let_each_group_in_through_the_groups_claim_of_each_login_method() {
    let (server, tunnels) = cloudflare_with(login_methods(&[VOIDAUTH, GITHUB], None)).await;
    holding(&server, Some("app-1"), Some("policy-1"), "app-2").await;
    assert!(tunnels.takes_groups());

    let shared = people(&[EMAIL], &["family", "friends"]);
    tunnels
        .publish(&tunnel(), &hostname(HOSTNAME), &shared)
        .await
        .unwrap();
    let group = |provider: &str, group: &str| {
        json!({"oidc": {
            "identity_provider_id": provider,
            "claim_name": "groups",
            "claim_value": group,
        }})
    };
    assert_eq!(
        writes(&server).await[1],
        write(
            "PUT /accounts/acc-1/access/apps/app-1/policies/policy-1",
            policy(
                "People",
                &json!([
                    {"email": {"email": EMAIL}},
                    group(VOIDAUTH, "family"),
                    group(GITHUB, "family"),
                    group(VOIDAUTH, "friends"),
                    group(GITHUB, "friends"),
                ])
            )
        )
    );
}

#[tokio::test]
async fn groups_without_a_login_method_are_refused_before_any_call() {
    let (server, tunnels) = cloudflare().await;
    assert!(!tunnels.takes_groups());
    let refused = tunnels
        .publish(
            &tunnel(),
            &hostname(HOSTNAME),
            &people(&[EMAIL], &["family"]),
        )
        .await;
    assert!(
        matches!(
            &refused,
            Err(Error::Invalid(message))
                if message == "[tunnel] access.allowed_identity_providers is needed for groups"
        ),
        "{refused:?}"
    );
    assert_eq!(calls(&server).await, Vec::<String>::new());
}

#[tokio::test]
async fn unpublish_deletes_the_application_then_the_record() {
    let (server, tunnels) = cloudflare().await;
    existing_record(&server).await;
    application_listed(&server, Some("app-1")).await;
    api("DELETE", "/accounts/acc-1/access/apps/app-1")
        .respond_with(answer(json!({"id": "app-1"})))
        .expect(1)
        .mount(&server)
        .await;
    api("DELETE", "/zones/zone-1/dns_records/record-1")
        .respond_with(answer(json!({"id": "record-1"})))
        .expect(1)
        .mount(&server)
        .await;

    tunnels
        .unpublish(&tunnel(), &hostname(HOSTNAME))
        .await
        .unwrap();
    let deletes: Vec<String> = calls(&server)
        .await
        .into_iter()
        .filter(|call| call.starts_with("DELETE"))
        .collect();
    assert_eq!(
        deletes,
        [
            "DELETE /accounts/acc-1/access/apps/app-1",
            "DELETE /zones/zone-1/dns_records/record-1",
        ]
    );
}

#[tokio::test]
async fn publish_refuses_a_hostname_whose_record_is_not_this_tunnel_s() {
    let elsewhere = format!("{OTHER_TUNNEL}.cfargotunnel.com");
    for (kind, content) in [("CNAME", elsewhere.as_str()), ("A", "203.0.113.7")] {
        let (server, tunnels) = cloudflare().await;
        record_pointing_at(&server, kind, content).await;

        let refused = tunnels
            .publish(&tunnel(), &hostname(HOSTNAME), &only_me())
            .await;
        assert!(
            matches!(
                &refused,
                Err(Error::Conflict(message)) if message
                    == "hostname adam.corral.example already has a DNS record that is not this tunnel's"
            ),
            "{kind}: {refused:?}"
        );
        assert_eq!(
            calls(&server).await,
            ["GET /zones/zone-1/dns_records"],
            "{kind}"
        );
    }
}

#[tokio::test]
async fn unpublish_leaves_a_hostname_whose_record_is_not_this_tunnel_s() {
    let (server, tunnels) = cloudflare().await;
    record_pointing_at(
        &server,
        "CNAME",
        &format!("{OTHER_TUNNEL}.cfargotunnel.com"),
    )
    .await;
    application_listed(&server, Some("app-1")).await;

    tunnels
        .unpublish(&tunnel(), &hostname(HOSTNAME))
        .await
        .unwrap();
    let calls = calls(&server).await;
    assert!(
        calls.iter().all(|call| call.starts_with("GET")),
        "{calls:?}"
    );
}

#[tokio::test]
async fn unpublish_with_nothing_to_remove_succeeds() {
    let (server, tunnels) = cloudflare().await;
    no_record(&server).await;
    api("GET", "/accounts/acc-1/access/apps")
        .respond_with(answer(json!([])))
        .mount(&server)
        .await;

    tunnels
        .unpublish(&tunnel(), &hostname(HOSTNAME))
        .await
        .unwrap();
    let calls = calls(&server).await;
    assert!(
        calls.iter().all(|call| call.starts_with("GET")),
        "{calls:?}"
    );
}

#[tokio::test]
async fn route_routes_the_address_as_a_32_through_the_tunnel() {
    let (server, tunnels) = cloudflare().await;
    api("GET", "/accounts/acc-1/teamnet/routes")
        .and(query_param("network_subset", "100.64.0.5/32"))
        .and(query_param("is_deleted", "false"))
        .respond_with(answer(json!([])))
        .mount(&server)
        .await;
    api("POST", "/accounts/acc-1/teamnet/routes")
        .and(body_json(json!({
            "network": "100.64.0.5/32",
            "tunnel_id": TUNNEL,
            "comment": "corral",
        })))
        .respond_with(answer(json!({"id": "route-1", "network": "100.64.0.5/32"})))
        .expect(1)
        .mount(&server)
        .await;

    tunnels.route(&tunnel(), ADDRESS).await.unwrap();
}

#[tokio::test]
async fn route_reuses_the_route_for_the_address() {
    let (server, tunnels) = cloudflare().await;
    route_through(&server, TUNNEL).await;
    api("POST", "/accounts/acc-1/teamnet/routes")
        .respond_with(answer(json!({"id": "route-2"})))
        .expect(0)
        .mount(&server)
        .await;

    tunnels.route(&tunnel(), ADDRESS).await.unwrap();
}

#[tokio::test]
async fn unroute_finds_the_route_by_its_network_and_deletes_it() {
    let (server, tunnels) = cloudflare().await;
    route_through(&server, TUNNEL).await;
    api("DELETE", "/accounts/acc-1/teamnet/routes/route-1")
        .respond_with(answer(json!({"id": "route-1"})))
        .expect(1)
        .mount(&server)
        .await;

    tunnels.unroute(&tunnel(), ADDRESS).await.unwrap();
}

#[tokio::test]
async fn route_refuses_an_address_routed_to_another_tunnel() {
    let (server, tunnels) = cloudflare().await;
    route_through(&server, OTHER_TUNNEL).await;

    let refused = tunnels.route(&tunnel(), ADDRESS).await;
    assert!(
        matches!(
            &refused,
            Err(Error::Conflict(message))
                if message == "private address 100.64.0.5 is routed to another tunnel"
        ),
        "{refused:?}"
    );
    assert_eq!(calls(&server).await, ["GET /accounts/acc-1/teamnet/routes"]);
}

#[tokio::test]
async fn unroute_leaves_another_tunnel_s_route() {
    let (server, tunnels) = cloudflare().await;
    route_through(&server, OTHER_TUNNEL).await;

    tunnels.unroute(&tunnel(), ADDRESS).await.unwrap();
    assert_eq!(calls(&server).await, ["GET /accounts/acc-1/teamnet/routes"]);
}

#[tokio::test]
async fn unroute_with_no_route_succeeds() {
    let (server, tunnels) = cloudflare().await;
    api("GET", "/accounts/acc-1/teamnet/routes")
        .respond_with(answer(json!([])))
        .mount(&server)
        .await;

    tunnels.unroute(&tunnel(), ADDRESS).await.unwrap();
    assert_eq!(calls(&server).await, ["GET /accounts/acc-1/teamnet/routes"]);
}

#[tokio::test]
async fn delete_ends_the_connections_then_deletes_the_tunnel() {
    let (server, tunnels) = cloudflare().await;
    api(
        "DELETE",
        &format!("/accounts/acc-1/cfd_tunnel/{TUNNEL}/connections"),
    )
    .respond_with(answer(json!({})))
    .expect(1)
    .mount(&server)
    .await;
    api("DELETE", &format!("/accounts/acc-1/cfd_tunnel/{TUNNEL}"))
        .respond_with(answer(json!({"id": TUNNEL})))
        .expect(1)
        .mount(&server)
        .await;

    tunnels.delete(&tunnel()).await.unwrap();
    assert_eq!(
        calls(&server).await,
        [
            format!("DELETE /accounts/acc-1/cfd_tunnel/{TUNNEL}/connections"),
            format!("DELETE /accounts/acc-1/cfd_tunnel/{TUNNEL}"),
        ]
    );
}

#[tokio::test]
async fn delete_of_a_tunnel_already_gone_succeeds() {
    let (server, tunnels) = cloudflare().await;
    api(
        "DELETE",
        &format!("/accounts/acc-1/cfd_tunnel/{TUNNEL}/connections"),
    )
    .respond_with(failure(404, 1003, "Tunnel not found"))
    .mount(&server)
    .await;
    api("DELETE", &format!("/accounts/acc-1/cfd_tunnel/{TUNNEL}"))
        .respond_with(failure(404, 1003, "Tunnel not found"))
        .expect(1)
        .mount(&server)
        .await;

    tunnels.delete(&tunnel()).await.unwrap();
}

#[tokio::test]
async fn set_ingress_of_a_tunnel_that_is_gone_succeeds() {
    let configurations = format!("/accounts/acc-1/cfd_tunnel/{TUNNEL}/configurations");
    let (server, tunnels) = cloudflare().await;
    api("PUT", &configurations)
        .respond_with(failure(404, 1003, "Tunnel not found"))
        .expect(1)
        .mount(&server)
        .await;
    tunnels.set_ingress(&tunnel(), &[]).await.unwrap();

    let (server, tunnels) = cloudflare().await;
    api("PUT", &configurations)
        .respond_with(failure(400, 1055, "Tunnel is deleted"))
        .expect(1)
        .mount(&server)
        .await;
    tunnel_listed(&server, json!([])).await;
    tunnels.set_ingress(&tunnel(), &[]).await.unwrap();
}

#[tokio::test]
async fn delete_of_a_tunnel_its_lookup_says_is_deleted_succeeds() {
    let (server, tunnels) = cloudflare().await;
    api(
        "DELETE",
        &format!("/accounts/acc-1/cfd_tunnel/{TUNNEL}/connections"),
    )
    .respond_with(failure(400, 1055, "Tunnel is deleted"))
    .mount(&server)
    .await;
    tunnel_listed(&server, json!([])).await;

    tunnels.delete(&tunnel()).await.unwrap();
}

#[tokio::test]
async fn unpublish_after_the_tunnel_is_gone_succeeds() {
    let (server, tunnels) = cloudflare().await;
    existing_record(&server).await;
    application_listed(&server, Some("app-1")).await;
    tunnel_listed(&server, json!([])).await;
    for gone in [
        "/accounts/acc-1/access/apps/app-1",
        "/zones/zone-1/dns_records/record-1",
    ] {
        api("DELETE", gone)
            .respond_with(failure(404, 1032, "Not found"))
            .expect(1)
            .mount(&server)
            .await;
    }

    tunnels
        .unpublish(&tunnel(), &hostname(HOSTNAME))
        .await
        .unwrap();
}

#[tokio::test]
async fn unroute_after_the_tunnel_is_gone_succeeds() {
    let (server, tunnels) = cloudflare().await;
    route_through(&server, TUNNEL).await;
    tunnel_listed(&server, json!([])).await;
    api("DELETE", "/accounts/acc-1/teamnet/routes/route-1")
        .respond_with(failure(404, 1003, "Route not found"))
        .expect(1)
        .mount(&server)
        .await;

    tunnels.unroute(&tunnel(), ADDRESS).await.unwrap();
}

#[tokio::test]
async fn a_failed_call_on_a_tunnel_that_still_exists_fails() {
    let (server, tunnels) = cloudflare().await;
    api(
        "PUT",
        &format!("/accounts/acc-1/cfd_tunnel/{TUNNEL}/configurations"),
    )
    .respond_with(failure(500, 10000, "Internal server error"))
    .mount(&server)
    .await;
    api(
        "DELETE",
        &format!("/accounts/acc-1/cfd_tunnel/{TUNNEL}/connections"),
    )
    .respond_with(failure(500, 10000, "Internal server error"))
    .mount(&server)
    .await;
    tunnel_listed(&server, json!([{"id": TUNNEL, "name": NAME}])).await;

    for failed in [
        tunnels.set_ingress(&tunnel(), &[]).await,
        tunnels.delete(&tunnel()).await,
    ] {
        assert_eq!(
            failed.unwrap_err().to_string(),
            "cloudflare: 500 10000 Internal server error"
        );
    }
}

#[tokio::test]
async fn a_failed_dns_call_names_the_status_and_cloudflare_s_error_without_the_token() {
    let (server, tunnels) = cloudflare().await;
    no_record(&server).await;
    api("POST", "/zones/zone-1/dns_records")
        .respond_with(failure(500, 10000, "Internal server error"))
        .mount(&server)
        .await;

    let failed = tunnels
        .publish(&tunnel(), &hostname(HOSTNAME), &only_me())
        .await
        .unwrap_err();
    assert!(matches!(failed, Error::Internal { .. }), "{failed:?}");
    let message = failed.to_string();
    assert_eq!(message, "cloudflare: 500 10000 Internal server error");
    assert!(!format!("{message} {failed:?}").contains(TOKEN));
    let calls = calls(&server).await;
    assert!(
        calls.iter().all(|call| !call.contains("/access/")),
        "{calls:?}"
    );
}

#[tokio::test]
async fn a_rate_limit_is_waited_out_and_the_call_made_once_more() {
    let (server, tunnels) = cloudflare().await;
    api("GET", "/accounts/acc-1/teamnet/routes")
        .respond_with(rate_limited("1"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    api("GET", "/accounts/acc-1/teamnet/routes")
        .respond_with(answer(json!([])))
        .mount(&server)
        .await;

    let began = Instant::now();
    tunnels.unroute(&tunnel(), ADDRESS).await.unwrap();
    assert!(began.elapsed() >= Duration::from_secs(1));
    assert_eq!(
        calls(&server).await,
        [
            "GET /accounts/acc-1/teamnet/routes",
            "GET /accounts/acc-1/teamnet/routes"
        ]
    );
}

#[tokio::test]
async fn a_second_rate_limit_fails_the_call() {
    let (server, tunnels) = cloudflare().await;
    api("GET", "/accounts/acc-1/teamnet/routes")
        .respond_with(rate_limited("0"))
        .expect(2)
        .mount(&server)
        .await;

    let failed = tunnels.unroute(&tunnel(), ADDRESS).await.unwrap_err();
    assert!(matches!(failed, Error::Internal { .. }), "{failed:?}");
    assert_eq!(
        failed.to_string(),
        "cloudflare: 429 971 Please wait and consider throttling your request speed"
    );
}

#[tokio::test]
async fn the_domain_is_the_zone_s_domain() {
    let (_server, tunnels) = cloudflare().await;
    assert_eq!(tunnels.domain(), "corral.example");
}
