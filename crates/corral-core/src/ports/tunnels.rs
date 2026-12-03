use std::net::Ipv4Addr;

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};

use crate::Result;
use crate::domain::{Email, GroupName, Hostname, TunnelRef};

/// What a connector presents to run a tunnel, which only the connector ever gets.
#[derive(Debug)]
pub struct TunnelToken(SecretString);

impl TunnelToken {
    #[must_use]
    pub fn new(token: String) -> Self {
        Self(SecretString::from(token))
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }
}

/// Where a tunnel sends the requests for one public hostname.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ingress {
    pub hostname: Hostname,
    /// Such as `http://localhost:8080`.
    pub service: String,
    /// Whether an HTTPS service's certificate goes unchecked.
    pub insecure: bool,
}

/// Who a public hostname lets in, as its audience resolves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Allowed {
    /// The sandbox's owner alone, by the email address of their account.
    Owner(Email),
    /// These email addresses, and the members of these groups of the identity provider.
    Some {
        emails: Vec<Email>,
        groups: Vec<GroupName>,
    },
    /// Anyone, without signing in.
    Everyone,
}

/// A tunnelling service that carries sandboxes' ports out of the home network. Every call is
/// idempotent, so making the calls of a failed exposure again finishes it, and the calls that
/// take something off a tunnel succeed once the tunnel itself is gone.
#[async_trait]
pub trait Tunnels: Send + Sync {
    /// The domain every public hostname is under, such as `corral.example`.
    fn domain(&self) -> &str;
    /// Whether `publish` can let in the members of an identity provider's group, which needs the
    /// login methods whose groups claim it reads.
    fn takes_groups(&self) -> bool;
    /// Creates the tunnel `name`, or returns the one that already has that name, with its token.
    async fn create(&self, name: &str) -> Result<(TunnelRef, TunnelToken)>;
    /// Sets the tunnel's ingress to `rules`, in place of the rules it had, and succeeds when the
    /// tunnel is gone.
    async fn set_ingress(&self, tunnel: &TunnelRef, rules: &[Ingress]) -> Result<()>;
    /// Brings `hostname` to the state `allowed` asks for, whatever state it is in: its record
    /// exists and points at the tunnel; its Access application exists, with the login methods
    /// the tunnel's config names, exactly when `allowed` is not `Everyone`; and that
    /// application's policy lets in exactly `allowed`. It keeps the record and the application
    /// the hostname already has, so a hostname answers throughout a change, and refuses with
    /// `Conflict` a hostname that already points elsewhere.
    async fn publish(
        &self,
        tunnel: &TunnelRef,
        hostname: &Hostname,
        allowed: &Allowed,
    ) -> Result<()>;
    /// Removes what `publish` made for `hostname` on the tunnel, leaves a hostname that points
    /// elsewhere alone, and succeeds when there is nothing to remove.
    async fn unpublish(&self, tunnel: &TunnelRef, hostname: &Hostname) -> Result<()>;
    /// Routes `address` of the private network through the tunnel. It reuses the tunnel's route
    /// for it, and refuses with `Conflict` an address routed through another tunnel.
    async fn route(&self, tunnel: &TunnelRef, address: Ipv4Addr) -> Result<()>;
    /// Removes the tunnel's route of `address`, leaves another tunnel's alone, and succeeds when
    /// there is none.
    async fn unroute(&self, tunnel: &TunnelRef, address: Ipv4Addr) -> Result<()>;
    /// Deletes the tunnel, and succeeds when it is already gone.
    async fn delete(&self, tunnel: &TunnelRef) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::TunnelToken;

    #[test]
    fn a_debug_print_never_shows_the_token() {
        let token = TunnelToken::new("eyJhIjoiYWNjb3VudCIsInQiOiJ0dW5uZWwifQ".to_owned());
        assert_eq!(token.expose(), "eyJhIjoiYWNjb3VudCIsInQiOiJ0dW5uZWwifQ");
        let printed = format!("{token:?} {:?}", Some(&token));
        assert!(!printed.contains("eyJ"), "{printed}");
    }
}
