use std::net::Ipv4Addr;

use async_trait::async_trait;
use corral_core::domain::{Audience, Hostname, TunnelRef};
use corral_core::ports::{Ingress, TunnelToken, Tunnels};
use corral_core::{Error, Result};
use reqwest::Method;
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::Api;
use crate::config::CloudflareConfig;

/// Remotely managed Cloudflare Tunnels in one account, with their public hostnames in one zone.
/// Each call looks up what it would make, by its exact name, before making it.
pub struct CloudflareTunnels {
    api: Api,
    account: String,
    zone: String,
    domain: String,
}

#[derive(Deserialize)]
struct Created {
    id: String,
}

/// Whose a hostname's DNS record or an address's route is.
enum Claim {
    /// The tunnel's, by this id.
    Ours(String),
    Theirs,
    Free,
}

impl Claim {
    fn of(listed: &[Value], ours: impl Fn(&Value) -> bool) -> Self {
        let id = listed
            .iter()
            .filter(|item| ours(item))
            .find_map(|item| item["id"].as_str());
        match id {
            Some(id) => Self::Ours(id.to_owned()),
            None if listed.is_empty() => Self::Free,
            None => Self::Theirs,
        }
    }
}

fn target(tunnel: &TunnelRef) -> String {
    format!("{}.cfargotunnel.com", tunnel.id)
}

impl CloudflareTunnels {
    pub fn new(config: CloudflareConfig, token: SecretString) -> Result<Self> {
        Ok(Self {
            api: Api::new(&config.base_url, token)?,
            account: format!("/accounts/{}", config.account_id),
            zone: format!("/zones/{}", config.zone_id),
            domain: config.domain,
        })
    }

    /// The listed items whose `field` is exactly `value`.
    async fn listed(
        &self,
        path: &str,
        query: &[(&str, &str)],
        field: &str,
        value: &str,
    ) -> Result<Vec<Value>> {
        let listed: Vec<Value> = self.api.get(path, query).await?;
        Ok(listed
            .into_iter()
            .filter(|item| item[field] == value)
            .collect())
    }

    /// The id of the listed item whose `field` is exactly `value`.
    async fn find(
        &self,
        path: &str,
        query: &[(&str, &str)],
        field: &str,
        value: &str,
    ) -> Result<Option<String>> {
        let listed = self.listed(path, query, field, value).await?;
        Ok(listed
            .iter()
            .find_map(|item| item["id"].as_str())
            .map(str::to_owned))
    }

    /// The tunnel's record is a CNAME to it; any other record for the name is someone else's.
    async fn record(&self, tunnel: &TunnelRef, hostname: &Hostname) -> Result<Claim> {
        let name = hostname.as_str();
        let records = format!("{}/dns_records", self.zone);
        let listed = self
            .listed(&records, &[("name", name)], "name", name)
            .await?;
        let target = target(tunnel);
        Ok(Claim::of(&listed, |record| {
            record["type"] == "CNAME" && record["content"] == target.as_str()
        }))
    }

    async fn application(&self, hostname: &Hostname) -> Result<Option<String>> {
        let domain = hostname.as_str();
        let apps = format!("{}/access/apps", self.account);
        let query = [("domain", domain), ("exact", "true")];
        self.find(&apps, &query, "domain", domain).await
    }

    async fn route_of(&self, tunnel: &TunnelRef, address: Ipv4Addr) -> Result<Claim> {
        let network = format!("{address}/32");
        let routes = format!("{}/teamnet/routes", self.account);
        let query = [
            ("network_subset", network.as_str()),
            ("is_deleted", "false"),
        ];
        let listed = self.listed(&routes, &query, "network", &network).await?;
        Ok(Claim::of(&listed, |route| {
            route["tunnel_id"] == tunnel.id.as_str()
        }))
    }

    /// What `called` answered, or success when the tunnel is no longer among those not deleted,
    /// since Cloudflare refuses calls made to a tunnel it has deleted.
    async fn unless_gone(&self, tunnel: &TunnelRef, called: Result<()>) -> Result<()> {
        let Err(error) = called else {
            return Ok(());
        };
        let tunnels = format!("{}/cfd_tunnel", self.account);
        let query = [("uuid", tunnel.id.as_str()), ("is_deleted", "false")];
        match self.find(&tunnels, &query, "id", &tunnel.id).await {
            Ok(None) => Ok(()),
            _ => Err(error),
        }
    }

    async fn make(&self, path: &str, body: &Value) -> Result<String> {
        let created: Created = self.api.send(Method::POST, path, body).await?;
        Ok(created.id)
    }
}

#[async_trait]
impl Tunnels for CloudflareTunnels {
    fn domain(&self) -> &str {
        &self.domain
    }

    async fn create(&self, name: &str) -> Result<(TunnelRef, TunnelToken)> {
        let tunnels = format!("{}/cfd_tunnel", self.account);
        let query = [("name", name), ("is_deleted", "false")];
        let id = if let Some(id) = self.find(&tunnels, &query, "name", name).await? {
            id
        } else {
            let body = json!({"name": name, "config_src": "cloudflare"});
            self.make(&tunnels, &body).await?
        };
        let token: String = self.api.get(&format!("{tunnels}/{id}/token"), &[]).await?;
        Ok((TunnelRef { id }, TunnelToken::new(token)))
    }

    async fn set_ingress(&self, tunnel: &TunnelRef, rules: &[Ingress]) -> Result<()> {
        let mut ingress: Vec<Value> = rules
            .iter()
            .map(|rule| {
                // cloudflared checks an HTTPS origin's certificate against the service URL's
                // host, localhost here, unless originServerName names the one it is for.
                let origin = if rule.insecure {
                    json!({"noTLSVerify": true})
                } else if rule.service.starts_with("https://") {
                    json!({"originServerName": rule.hostname.as_str()})
                } else {
                    json!({})
                };
                json!({
                    "hostname": rule.hostname.as_str(),
                    "service": rule.service,
                    "originRequest": origin,
                })
            })
            .collect();
        ingress.push(json!({"service": "http_status:404"}));
        let configurations = format!("{}/cfd_tunnel/{}/configurations", self.account, tunnel.id);
        let body = json!({"config": {"ingress": ingress}});
        let put = self.api.put_unless_missing(&configurations, &body).await;
        self.unless_gone(tunnel, put).await
    }

    async fn publish(
        &self,
        tunnel: &TunnelRef,
        hostname: &Hostname,
        audience: &Audience,
        email: Option<&str>,
    ) -> Result<()> {
        if *audience == Audience::OnlyMe && email.is_none() {
            return Err(Error::Invalid(
                "\"Only me\" needs an email address".to_owned(),
            ));
        }
        match self.record(tunnel, hostname).await? {
            Claim::Ours(_) => {}
            Claim::Theirs => {
                return Err(Error::Conflict(format!(
                    "hostname {hostname} already has a DNS record that is not this tunnel's"
                )));
            }
            Claim::Free => {
                let body = json!({
                    "type": "CNAME",
                    "proxied": true,
                    "name": hostname.as_str(),
                    "content": target(tunnel),
                });
                self.make(&format!("{}/dns_records", self.zone), &body)
                    .await?;
            }
        }
        let (Audience::OnlyMe, Some(email)) = (audience, email) else {
            return Ok(());
        };
        let apps = format!("{}/access/apps", self.account);
        let app = if let Some(app) = self.application(hostname).await? {
            let policies: Vec<Value> = self.api.get(&format!("{apps}/{app}/policies"), &[]).await?;
            if !policies.is_empty() {
                return Ok(());
            }
            app
        } else {
            let body = json!({
                "name": hostname.as_str(),
                "domain": hostname.as_str(),
                "type": "self_hosted",
                "session_duration": "24h",
            });
            self.make(&apps, &body).await?
        };
        let policy = json!({
            "name": "Only me",
            "decision": "allow",
            "include": [{"email": {"email": email}}],
        });
        self.make(&format!("{apps}/{app}/policies"), &policy)
            .await
            .map(drop)
    }

    /// Acts only when the hostname's record is the tunnel's: `publish` makes the record before
    /// the application and this deletes the application first, so the tunnel's application never
    /// outlives its record.
    async fn unpublish(&self, tunnel: &TunnelRef, hostname: &Hostname) -> Result<()> {
        let Claim::Ours(record) = self.record(tunnel, hostname).await? else {
            return Ok(());
        };
        if let Some(app) = self.application(hostname).await? {
            let app = format!("{}/access/apps/{app}", self.account);
            self.api.delete(&app).await?;
        }
        let record = format!("{}/dns_records/{record}", self.zone);
        self.api.delete(&record).await
    }

    async fn route(&self, tunnel: &TunnelRef, address: Ipv4Addr) -> Result<()> {
        match self.route_of(tunnel, address).await? {
            Claim::Ours(_) => Ok(()),
            Claim::Theirs => Err(Error::Conflict(format!(
                "private address {address} is routed to another tunnel"
            ))),
            Claim::Free => {
                let body = json!({
                    "network": format!("{address}/32"),
                    "tunnel_id": tunnel.id,
                    "comment": "corral",
                });
                self.make(&format!("{}/teamnet/routes", self.account), &body)
                    .await
                    .map(drop)
            }
        }
    }

    async fn unroute(&self, tunnel: &TunnelRef, address: Ipv4Addr) -> Result<()> {
        if let Claim::Ours(route) = self.route_of(tunnel, address).await? {
            let route = format!("{}/teamnet/routes/{route}", self.account);
            self.api.delete(&route).await?;
        }
        Ok(())
    }

    async fn delete(&self, tunnel: &TunnelRef) -> Result<()> {
        let path = format!("{}/cfd_tunnel/{}", self.account, tunnel.id);
        let deleted = async {
            self.api.delete(&format!("{path}/connections")).await?;
            self.api.delete(&path).await
        };
        let deleted = deleted.await;
        self.unless_gone(tunnel, deleted).await
    }
}
