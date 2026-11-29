use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use async_trait::async_trait;

use super::lock;
use crate::domain::{Audience, Hostname, TunnelRef};
use crate::ports::{Ingress, TunnelToken, Tunnels};
use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TunnelCall {
    Create(String),
    SetIngress(TunnelRef, Vec<Ingress>),
    Publish(TunnelRef, Hostname, Audience, Option<String>),
    Unpublish(TunnelRef, Hostname),
    Route(TunnelRef, Ipv4Addr),
    Unroute(TunnelRef, Ipv4Addr),
    Delete(TunnelRef),
}

/// Tunnels that reach nothing: it records every call, a failed one too, and keeps one tunnel
/// per name until it is deleted.
pub struct MemoryTunnels {
    domain: String,
    calls: Mutex<Vec<TunnelCall>>,
    tunnels: Mutex<Vec<(String, TunnelRef)>>,
    created: AtomicU64,
    fail_next: AtomicBool,
}

impl MemoryTunnels {
    #[must_use]
    pub fn new(domain: &str) -> Self {
        Self {
            domain: domain.to_owned(),
            calls: Mutex::new(Vec::new()),
            tunnels: Mutex::new(Vec::new()),
            created: AtomicU64::new(0),
            fail_next: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn calls(&self) -> Vec<TunnelCall> {
        lock(&self.calls).clone()
    }

    /// The next call fails, as the service failing in the middle of an exposure, and the ones
    /// after it succeed.
    pub fn fail_next_call(&self) {
        self.fail_next.store(true, Ordering::SeqCst);
    }

    fn call(&self, call: TunnelCall) -> Result<()> {
        lock(&self.calls).push(call);
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(Error::internal("tunnels", "the tunnelling service failed"));
        }
        Ok(())
    }
}

fn token_of(tunnel: &TunnelRef) -> TunnelToken {
    TunnelToken::new(format!("token-of-{}", tunnel.id))
}

#[async_trait]
impl Tunnels for MemoryTunnels {
    fn domain(&self) -> &str {
        &self.domain
    }

    async fn create(&self, name: &str) -> Result<(TunnelRef, TunnelToken)> {
        self.call(TunnelCall::Create(name.to_owned()))?;
        let mut tunnels = lock(&self.tunnels);
        if let Some((_, tunnel)) = tunnels.iter().find(|(named, _)| named == name) {
            return Ok((tunnel.clone(), token_of(tunnel)));
        }
        let created = self.created.fetch_add(1, Ordering::SeqCst) + 1;
        let tunnel = TunnelRef {
            id: format!("tunnel-{created}"),
        };
        tunnels.push((name.to_owned(), tunnel.clone()));
        Ok((tunnel.clone(), token_of(&tunnel)))
    }

    async fn set_ingress(&self, tunnel: &TunnelRef, rules: &[Ingress]) -> Result<()> {
        self.call(TunnelCall::SetIngress(tunnel.clone(), rules.to_vec()))
    }

    async fn publish(
        &self,
        tunnel: &TunnelRef,
        hostname: &Hostname,
        audience: &Audience,
        email: Option<&str>,
    ) -> Result<()> {
        self.call(TunnelCall::Publish(
            tunnel.clone(),
            hostname.clone(),
            *audience,
            email.map(str::to_owned),
        ))
    }

    async fn unpublish(&self, tunnel: &TunnelRef, hostname: &Hostname) -> Result<()> {
        self.call(TunnelCall::Unpublish(tunnel.clone(), hostname.clone()))
    }

    async fn route(&self, tunnel: &TunnelRef, address: Ipv4Addr) -> Result<()> {
        self.call(TunnelCall::Route(tunnel.clone(), address))
    }

    async fn unroute(&self, tunnel: &TunnelRef, address: Ipv4Addr) -> Result<()> {
        self.call(TunnelCall::Unroute(tunnel.clone(), address))
    }

    async fn delete(&self, tunnel: &TunnelRef) -> Result<()> {
        self.call(TunnelCall::Delete(tunnel.clone()))?;
        lock(&self.tunnels).retain(|(_, kept)| kept != tunnel);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::{MemoryTunnels, TunnelCall};
    use crate::Error;
    use crate::domain::{Audience, Hostname};
    use crate::ports::{Ingress, Tunnels};

    #[tokio::test]
    async fn the_fake_records_every_call_and_creates_one_tunnel_per_name() {
        let tunnels = MemoryTunnels::new("corral.example");
        assert_eq!(tunnels.domain(), "corral.example");
        let (main, token) = tunnels.create("corral-main").await.unwrap();
        let (again, same) = tunnels.create("corral-main").await.unwrap();
        let (other, _) = tunnels.create("corral-other").await.unwrap();
        assert_eq!(again, main);
        assert_eq!(same.expose(), token.expose());
        assert_ne!(other, main);
        let hostname = Hostname::parse("adam.corral.example").unwrap();
        let rules = [Ingress {
            hostname: hostname.clone(),
            service: "http://localhost:8080".to_owned(),
            insecure: false,
        }];
        let address = Ipv4Addr::new(100, 64, 0, 1);
        tunnels.set_ingress(&main, &rules).await.unwrap();
        tunnels
            .publish(
                &main,
                &hostname,
                &Audience::OnlyMe,
                Some("adam@example.com"),
            )
            .await
            .unwrap();
        tunnels.route(&main, address).await.unwrap();
        tunnels.unroute(&main, address).await.unwrap();
        tunnels.unpublish(&main, &hostname).await.unwrap();
        tunnels.delete(&main).await.unwrap();
        let (recreated, _) = tunnels.create("corral-main").await.unwrap();
        assert_ne!(recreated, main);
        assert_eq!(
            tunnels.calls(),
            [
                TunnelCall::Create("corral-main".to_owned()),
                TunnelCall::Create("corral-main".to_owned()),
                TunnelCall::Create("corral-other".to_owned()),
                TunnelCall::SetIngress(main.clone(), rules.to_vec()),
                TunnelCall::Publish(
                    main.clone(),
                    hostname.clone(),
                    Audience::OnlyMe,
                    Some("adam@example.com".to_owned())
                ),
                TunnelCall::Route(main.clone(), address),
                TunnelCall::Unroute(main.clone(), address),
                TunnelCall::Unpublish(main.clone(), hostname),
                TunnelCall::Delete(main),
                TunnelCall::Create("corral-main".to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn the_fake_fails_the_next_call_once_when_told() {
        let tunnels = MemoryTunnels::new("corral.example");
        tunnels.fail_next_call();
        assert!(matches!(
            tunnels.create("corral-main").await,
            Err(Error::Internal { .. })
        ));
        let (main, _) = tunnels.create("corral-main").await.unwrap();
        tunnels.delete(&main).await.unwrap();
        assert_eq!(
            tunnels.calls(),
            [
                TunnelCall::Create("corral-main".to_owned()),
                TunnelCall::Create("corral-main".to_owned()),
                TunnelCall::Delete(main),
            ]
        );
    }
}
