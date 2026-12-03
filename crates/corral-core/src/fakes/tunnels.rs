use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::Poll;

use async_trait::async_trait;

use super::lock;
use crate::domain::{Hostname, TunnelRef};
use crate::ports::{Allowed, Ingress, TunnelToken, Tunnels};
use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TunnelCall {
    Create(String),
    SetIngress(TunnelRef, Vec<Ingress>),
    Publish(TunnelRef, Hostname, Allowed),
    Unpublish(TunnelRef, Hostname),
    Route(TunnelRef, Ipv4Addr),
    Unroute(TunnelRef, Ipv4Addr),
    Delete(TunnelRef),
}

/// The Access application of a public hostname. Updating it keeps its id, and only a new one
/// gets a new id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessApplication {
    pub id: String,
    pub allowed: Allowed,
}

/// Which calls a failure is meant for.
type Matching = fn(&TunnelCall) -> bool;

/// Tunnels that reach nothing: it records every call, a failed one too, and keeps one tunnel
/// per name until it is deleted and one Access application per public hostname that is not open
/// to everyone. Each call gives way once, as a call over the network would, so calls made at the
/// same moment interleave. It takes groups once a test says so.
pub struct MemoryTunnels {
    domain: String,
    takes_groups: AtomicBool,
    calls: Mutex<Vec<TunnelCall>>,
    tunnels: Mutex<Vec<(String, TunnelRef)>>,
    created: AtomicU64,
    applications: Mutex<BTreeMap<Hostname, AccessApplication>>,
    applications_made: AtomicU64,
    /// Which call fails next, once.
    failing: Mutex<Option<Matching>>,
}

impl MemoryTunnels {
    #[must_use]
    pub fn new(domain: &str) -> Self {
        Self {
            domain: domain.to_owned(),
            takes_groups: AtomicBool::new(false),
            calls: Mutex::new(Vec::new()),
            tunnels: Mutex::new(Vec::new()),
            created: AtomicU64::new(0),
            applications: Mutex::new(BTreeMap::new()),
            applications_made: AtomicU64::new(0),
            failing: Mutex::new(None),
        }
    }

    pub fn set_takes_groups(&self, takes: bool) {
        self.takes_groups.store(takes, Ordering::SeqCst);
    }

    #[must_use]
    pub fn calls(&self) -> Vec<TunnelCall> {
        lock(&self.calls).clone()
    }

    #[must_use]
    pub fn application(&self, hostname: &Hostname) -> Option<AccessApplication> {
        lock(&self.applications).get(hostname).cloned()
    }

    /// The next call fails, as the service failing in the middle of an exposure, and the ones
    /// after it succeed.
    pub fn fail_next_call(&self) {
        *lock(&self.failing) = Some(|_| true);
    }

    /// The next ingress update fails, and the calls after it succeed.
    pub fn fail_next_ingress(&self) {
        *lock(&self.failing) = Some(|call| matches!(call, TunnelCall::SetIngress(..)));
    }

    /// The next unpublish fails, and the calls after it succeed.
    pub fn fail_next_unpublish(&self) {
        *lock(&self.failing) = Some(|call| matches!(call, TunnelCall::Unpublish(..)));
    }

    async fn call(&self, call: TunnelCall) -> Result<()> {
        give_way().await;
        let fails = {
            let mut failing = lock(&self.failing);
            let fails = failing.is_some_and(|matching| matching(&call));
            if fails {
                *failing = None;
            }
            fails
        };
        lock(&self.calls).push(call);
        if fails {
            return Err(Error::internal("tunnels", "the tunnelling service failed"));
        }
        Ok(())
    }
}

async fn give_way() {
    let mut given = false;
    std::future::poll_fn(|context| {
        if given {
            return Poll::Ready(());
        }
        given = true;
        context.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

fn token_of(tunnel: &TunnelRef) -> TunnelToken {
    TunnelToken::new(format!("token-of-{}", tunnel.id))
}

#[async_trait]
impl Tunnels for MemoryTunnels {
    fn domain(&self) -> &str {
        &self.domain
    }

    fn takes_groups(&self) -> bool {
        self.takes_groups.load(Ordering::SeqCst)
    }

    async fn create(&self, name: &str) -> Result<(TunnelRef, TunnelToken)> {
        self.call(TunnelCall::Create(name.to_owned())).await?;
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
            .await
    }

    async fn publish(
        &self,
        tunnel: &TunnelRef,
        hostname: &Hostname,
        allowed: &Allowed,
    ) -> Result<()> {
        self.call(TunnelCall::Publish(
            tunnel.clone(),
            hostname.clone(),
            allowed.clone(),
        ))
        .await?;
        let mut applications = lock(&self.applications);
        match (allowed, applications.get_mut(hostname)) {
            (Allowed::Everyone, _) => {
                applications.remove(hostname);
            }
            (_, Some(application)) => application.allowed = allowed.clone(),
            (_, None) => {
                let made = self.applications_made.fetch_add(1, Ordering::SeqCst) + 1;
                let application = AccessApplication {
                    id: format!("app-{made}"),
                    allowed: allowed.clone(),
                };
                applications.insert(hostname.clone(), application);
            }
        }
        Ok(())
    }

    async fn unpublish(&self, tunnel: &TunnelRef, hostname: &Hostname) -> Result<()> {
        self.call(TunnelCall::Unpublish(tunnel.clone(), hostname.clone()))
            .await?;
        lock(&self.applications).remove(hostname);
        Ok(())
    }

    async fn route(&self, tunnel: &TunnelRef, address: Ipv4Addr) -> Result<()> {
        self.call(TunnelCall::Route(tunnel.clone(), address)).await
    }

    async fn unroute(&self, tunnel: &TunnelRef, address: Ipv4Addr) -> Result<()> {
        self.call(TunnelCall::Unroute(tunnel.clone(), address))
            .await
    }

    async fn delete(&self, tunnel: &TunnelRef) -> Result<()> {
        self.call(TunnelCall::Delete(tunnel.clone())).await?;
        lock(&self.tunnels).retain(|(_, kept)| kept != tunnel);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::{AccessApplication, MemoryTunnels, TunnelCall};
    use crate::Error;
    use crate::domain::{Email, GroupName, Hostname};
    use crate::ports::{Allowed, Ingress, Tunnels};

    fn adam() -> Allowed {
        Allowed::Owner(Email::parse("adam@example.com").unwrap())
    }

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
        tunnels.publish(&main, &hostname, &adam()).await.unwrap();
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
                TunnelCall::Publish(main.clone(), hostname.clone(), adam()),
                TunnelCall::Route(main.clone(), address),
                TunnelCall::Unroute(main.clone(), address),
                TunnelCall::Unpublish(main.clone(), hostname),
                TunnelCall::Delete(main),
                TunnelCall::Create("corral-main".to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn the_fake_keeps_a_hostname_s_application_until_everyone_may_open_it() {
        let tunnels = MemoryTunnels::new("corral.example");
        let (main, _) = tunnels.create("corral-main").await.unwrap();
        let hostname = Hostname::parse("adam.corral.example").unwrap();
        let people = Allowed::Some {
            emails: vec![Email::parse("bob@example.com").unwrap()],
            groups: vec![GroupName::parse("family").unwrap()],
        };
        let application = |id: &str, allowed: &Allowed| {
            Some(AccessApplication {
                id: id.to_owned(),
                allowed: allowed.clone(),
            })
        };

        tunnels.publish(&main, &hostname, &adam()).await.unwrap();
        assert_eq!(
            tunnels.application(&hostname),
            application("app-1", &adam())
        );
        tunnels.publish(&main, &hostname, &people).await.unwrap();
        assert_eq!(
            tunnels.application(&hostname),
            application("app-1", &people),
            "an update keeps the application"
        );
        tunnels
            .publish(&main, &hostname, &Allowed::Everyone)
            .await
            .unwrap();
        assert_eq!(tunnels.application(&hostname), None);
        tunnels.publish(&main, &hostname, &adam()).await.unwrap();
        assert_eq!(
            tunnels.application(&hostname),
            application("app-2", &adam())
        );
        tunnels.fail_next_call();
        assert!(tunnels.publish(&main, &hostname, &people).await.is_err());
        assert_eq!(
            tunnels.application(&hostname),
            application("app-2", &adam()),
            "a failed publish changes nothing"
        );
        tunnels.unpublish(&main, &hostname).await.unwrap();
        assert_eq!(tunnels.application(&hostname), None);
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
        tunnels.fail_next_ingress();
        tunnels
            .route(&main, Ipv4Addr::new(100, 64, 0, 1))
            .await
            .unwrap();
        assert!(matches!(
            tunnels.set_ingress(&main, &[]).await,
            Err(Error::Internal { .. })
        ));
        tunnels.set_ingress(&main, &[]).await.unwrap();
        tunnels.delete(&main).await.unwrap();
        assert_eq!(
            tunnels.calls(),
            [
                TunnelCall::Create("corral-main".to_owned()),
                TunnelCall::Create("corral-main".to_owned()),
                TunnelCall::Route(main.clone(), Ipv4Addr::new(100, 64, 0, 1)),
                TunnelCall::SetIngress(main.clone(), Vec::new()),
                TunnelCall::SetIngress(main.clone(), Vec::new()),
                TunnelCall::Delete(main),
            ]
        );
    }

    #[tokio::test]
    async fn the_fake_counts_a_tunnel_it_deleted_as_cleared() {
        let tunnels = MemoryTunnels::new("corral.example");
        let (main, _) = tunnels.create("corral-main").await.unwrap();
        tunnels.delete(&main).await.unwrap();
        let hostname = Hostname::parse("adam.corral.example").unwrap();
        let address = Ipv4Addr::new(100, 64, 0, 1);
        tunnels.set_ingress(&main, &[]).await.unwrap();
        tunnels.unpublish(&main, &hostname).await.unwrap();
        tunnels.unroute(&main, address).await.unwrap();
        tunnels.delete(&main).await.unwrap();
        let (again, _) = tunnels.create("corral-main").await.unwrap();
        assert_ne!(
            again, main,
            "a deleted tunnel is not made again by its name"
        );
    }
}
