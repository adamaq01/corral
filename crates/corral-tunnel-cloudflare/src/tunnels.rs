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

impl CloudflareTunnels {
    pub fn new(config: CloudflareConfig, token: SecretString) -> Result<Self> {
        Ok(Self {
            api: Api::new(&config.base_url, token)?,
            account: format!("/accounts/{}", config.account_id),
            zone: format!("/zones/{}", config.zone_id),
            domain: config.domain,
        })
    }

    /// The id of the listed item whose `field` is exactly `value`.
    async fn find(
        &self,
        path: &str,
        query: &[(&str, &str)],
        field: &str,
        value: &str,
    ) -> Result<Option<String>> {
        let listed: Vec<Value> = self.api.get(path, query).await?;
        Ok(listed
            .iter()
            .find(|item| item[field] == value)
            .and_then(|item| item["id"].as_str())
            .map(str::to_owned))
    }

    async fn record(&self, hostname: &Hostname) -> Result<Option<String>> {
        let name = hostname.as_str();
        let records = format!("{}/dns_records", self.zone);
        self.find(&records, &[("name", name)], "name", name).await
    }

    async fn application(&self, hostname: &Hostname) -> Result<Option<String>> {
        let domain = hostname.as_str();
        let apps = format!("{}/access/apps", self.account);
        let query = [("domain", domain), ("exact", "true")];
        self.find(&apps, &query, "domain", domain).await
    }

    async fn route_of(&self, network: &str) -> Result<Option<String>> {
        let routes = format!("{}/teamnet/routes", self.account);
        let query = [("network_subset", network), ("is_deleted", "false")];
        self.find(&routes, &query, "network", network).await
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
                let origin = if rule.insecure {
                    json!({"noTLSVerify": true})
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
        self.api
            .send::<Value>(Method::PUT, &configurations, &body)
            .await
            .map(drop)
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
        if self.record(hostname).await?.is_none() {
            let body = json!({
                "type": "CNAME",
                "proxied": true,
                "name": hostname.as_str(),
                "content": format!("{}.cfargotunnel.com", tunnel.id),
            });
            self.make(&format!("{}/dns_records", self.zone), &body)
                .await?;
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

    async fn unpublish(&self, hostname: &Hostname) -> Result<()> {
        if let Some(app) = self.application(hostname).await? {
            let app = format!("{}/access/apps/{app}", self.account);
            self.api.delete(&app).await?;
        }
        if let Some(record) = self.record(hostname).await? {
            let record = format!("{}/dns_records/{record}", self.zone);
            self.api.delete(&record).await?;
        }
        Ok(())
    }

    async fn route(&self, tunnel: &TunnelRef, address: Ipv4Addr) -> Result<()> {
        let network = format!("{address}/32");
        if self.route_of(&network).await?.is_none() {
            let body = json!({"network": network, "tunnel_id": tunnel.id, "comment": "corral"});
            self.make(&format!("{}/teamnet/routes", self.account), &body)
                .await?;
        }
        Ok(())
    }

    async fn unroute(&self, address: Ipv4Addr) -> Result<()> {
        if let Some(route) = self.route_of(&format!("{address}/32")).await? {
            let route = format!("{}/teamnet/routes/{route}", self.account);
            self.api.delete(&route).await?;
        }
        Ok(())
    }

    async fn delete(&self, tunnel: &TunnelRef) -> Result<()> {
        let path = format!("{}/cfd_tunnel/{}", self.account, tunnel.id);
        self.api.delete(&format!("{path}/connections")).await?;
        self.api.delete(&path).await
    }
}
