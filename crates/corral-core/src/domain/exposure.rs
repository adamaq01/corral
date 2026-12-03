use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

use super::{Email, GroupName, Handle, Hostname, Port, Protocol, SecretId};
use crate::{Error, Result};

const MAX_PORTS: usize = 16;
const MAX_SHARED: usize = 32;

/// What a public hostname's port speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Http,
    /// With `insecure`, its certificate is not checked, as for a self-signed one.
    Https {
        insecure: bool,
    },
}

/// Who may open a public hostname.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Audience {
    /// Only the sandbox's owner, by the email address of their account.
    OnlyMe,
    /// The owner and the people it is shared with.
    People(Share),
    Anyone,
}

/// Who a "People" hostname is shared with besides its owner: email addresses, groups of the
/// identity provider and other members, at most 32 of each, each once, and at least one in all.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ShareInput")]
pub struct Share {
    emails: Vec<Email>,
    groups: Vec<GroupName>,
    members: Vec<Handle>,
}

#[derive(Deserialize)]
struct ShareInput {
    emails: Vec<Email>,
    groups: Vec<GroupName>,
    members: Vec<Handle>,
}

impl TryFrom<ShareInput> for Share {
    type Error = Error;

    fn try_from(input: ShareInput) -> Result<Self> {
        Self::new(input.emails, input.groups, input.members)
    }
}

impl Share {
    /// Keeps the first of each repeated entry, and refuses more than 32 of a kind or none at all.
    pub fn new(emails: Vec<Email>, groups: Vec<GroupName>, members: Vec<Handle>) -> Result<Self> {
        let share = Self {
            emails: once_each(emails),
            groups: once_each(groups),
            members: once_each(members),
        };
        for (count, kind) in [
            (share.emails.len(), "email addresses"),
            (share.groups.len(), "groups"),
            (share.members.len(), "members"),
        ] {
            if count > MAX_SHARED {
                return Err(Error::Invalid(format!(
                    "a hostname is shared with at most {MAX_SHARED} {kind}"
                )));
            }
        }
        if share.emails.is_empty() && share.groups.is_empty() && share.members.is_empty() {
            return Err(Error::Invalid(
                "sharing a hostname needs an email address, a group or a member".to_owned(),
            ));
        }
        Ok(share)
    }

    #[must_use]
    pub fn emails(&self) -> &[Email] {
        &self.emails
    }

    #[must_use]
    pub fn groups(&self) -> &[GroupName] {
        &self.groups
    }

    #[must_use]
    pub fn members(&self) -> &[Handle] {
        &self.members
    }
}

fn once_each<T: PartialEq>(listed: Vec<T>) -> Vec<T> {
    let mut kept = Vec::with_capacity(listed.len());
    for item in listed {
        if !kept.contains(&item) {
            kept.push(item);
        }
    }
    kept
}

/// A port a sandbox exposes outside the home network. A `pending` one is not set up on the
/// tunnel yet, and a `removing` one is being taken off it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exposure {
    Hostname {
        port: Port,
        origin: Origin,
        audience: Audience,
        hostname: Hostname,
        pending: bool,
        /// Its audience changed since it was last published, so the tunnel still lets in the
        /// one before.
        audience_pending: bool,
        removing: bool,
    },
    /// At the sandbox's private address, which members reach through WARP.
    Private {
        port: Port,
        pending: bool,
        removing: bool,
    },
}

impl Exposure {
    #[must_use]
    pub fn port(&self) -> Port {
        match self {
            Self::Hostname { port, .. } | Self::Private { port, .. } => *port,
        }
    }

    #[must_use]
    pub fn pending(&self) -> bool {
        match self {
            Self::Hostname { pending, .. } | Self::Private { pending, .. } => *pending,
        }
    }

    #[must_use]
    pub fn removing(&self) -> bool {
        match self {
            Self::Hostname { removing, .. } | Self::Private { removing, .. } => *removing,
        }
    }

    pub fn mark_removing(&mut self) {
        match self {
            Self::Hostname { removing, .. } | Self::Private { removing, .. } => *removing = true,
        }
    }
}

/// The tunnelling service's name for a tunnel.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TunnelRef {
    pub id: String,
}

/// The tunnel a sandbox's exposures go through. Its token's value is kept in the secret store,
/// under the sandbox's owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tunnel {
    pub r#ref: TunnelRef,
    pub token: SecretId,
    pub phase: TunnelPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelPhase {
    Live,
    /// Being deleted, with what it publishes and routes.
    Deleting,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exposures {
    pub tunnel: Option<Tunnel>,
    /// Where the private network reaches the sandbox, once a private port asked for one.
    pub private_address: Option<Ipv4Addr>,
    /// Raised each time the tunnel's ingress changes.
    pub ingress_version: u64,
    /// The tunnel's ingress still has a public hostname taken off it, until it is sent again.
    pub ingress_pending: bool,
    /// In port order.
    pub ports: Vec<Exposure>,
}

impl Exposures {
    /// Refuses a port already exposed, a 17th port, and a public hostname on a UDP port.
    pub fn expose(&mut self, exposure: Exposure) -> Result<()> {
        let hostname = matches!(exposure, Exposure::Hostname { .. });
        let place = self.place(exposure.port(), hostname)?;
        self.ports.insert(place, exposure);
        Ok(())
    }

    /// Refuses what `expose` would, before a public hostname is drawn for the port.
    pub fn check(&self, port: Port, hostname: bool) -> Result<()> {
        self.place(port, hostname).map(drop)
    }

    fn place(&self, port: Port, hostname: bool) -> Result<usize> {
        if hostname && port.protocol() != Protocol::Tcp {
            return Err(Error::Invalid(
                "a public hostname needs a tcp port".to_owned(),
            ));
        }
        let Err(place) = self.ports.binary_search_by_key(&port, Exposure::port) else {
            return Err(Error::Invalid(format!("port {port} is already exposed")));
        };
        if self.ports.len() >= MAX_PORTS {
            return Err(Error::Invalid(format!(
                "a sandbox exposes at most {MAX_PORTS} ports"
            )));
        }
        Ok(place)
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;

    use super::{Audience, Exposure, Exposures, Origin, Share};
    use crate::domain::{Email, GroupName, Handle, Hostname, Port, Protocol};
    use crate::{Error, Result};

    fn emails(names: &[&str]) -> Vec<Email> {
        names
            .iter()
            .map(|name| Email::parse(&format!("{name}@example.com")).unwrap())
            .collect()
    }

    fn groups(names: &[&str]) -> Vec<GroupName> {
        names
            .iter()
            .map(|name| GroupName::parse(name).unwrap())
            .collect()
    }

    fn members(names: &[&str]) -> Vec<Handle> {
        names
            .iter()
            .map(|name| Handle::parse(name).unwrap())
            .collect()
    }

    fn numbered(count: usize) -> Vec<String> {
        (1..=count).map(|n| format!("p{n}")).collect()
    }

    #[test]
    fn an_audience_is_shared_with_at_most_32_of_each_kind() {
        let full = numbered(32);
        let full: Vec<&str> = full.iter().map(String::as_str).collect();
        let share = Share::new(emails(&full), groups(&full), members(&full)).unwrap();
        assert_eq!(
            (
                share.emails().len(),
                share.groups().len(),
                share.members().len()
            ),
            (32, 32, 32)
        );
        let over = numbered(33);
        let over: Vec<&str> = over.iter().map(String::as_str).collect();
        for (share, kind) in [
            (
                Share::new(emails(&over), groups(&full), Vec::new()),
                "email addresses",
            ),
            (Share::new(Vec::new(), groups(&over), Vec::new()), "groups"),
            (
                Share::new(emails(&full), Vec::new(), members(&over)),
                "members",
            ),
        ] {
            assert_eq!(
                invalid(share),
                format!("a hostname is shared with at most 32 {kind}")
            );
        }
    }

    #[test]
    fn an_audience_shares_each_entry_once_in_the_order_given() {
        let share = Share::new(
            emails(&["bob", "eve", "bob"]),
            groups(&["family", "family"]),
            members(&["eve", "bob", "eve"]),
        )
        .unwrap();
        assert_eq!(share.emails(), emails(&["bob", "eve"]));
        assert_eq!(share.groups(), groups(&["family"]));
        assert_eq!(share.members(), members(&["eve", "bob"]));
        let repeated = vec!["bob"; 40];
        let once = Share::new(emails(&repeated), Vec::new(), Vec::new()).unwrap();
        assert_eq!(once.emails(), emails(&["bob"]));
    }

    #[test]
    fn an_audience_shared_with_nobody_is_refused() {
        assert_eq!(
            invalid(Share::new(Vec::new(), Vec::new(), Vec::new())),
            "sharing a hostname needs an email address, a group or a member"
        );
        for share in [
            Share::new(emails(&["bob"]), Vec::new(), Vec::new()),
            Share::new(Vec::new(), groups(&["family"]), Vec::new()),
            Share::new(Vec::new(), Vec::new(), members(&["eve"])),
        ] {
            share.unwrap();
        }
    }

    #[test]
    fn an_audience_is_stored_as_json_and_read_back_under_its_rules() {
        let people = Audience::People(
            Share::new(emails(&["bob"]), groups(&["family"]), members(&["eve"])).unwrap(),
        );
        for (audience, stored) in [
            (Audience::OnlyMe, r#""only-me""#),
            (Audience::Anyone, r#""anyone""#),
            (
                people,
                r#"{"people":{"emails":["bob@example.com"],"groups":["family"],"members":["eve"]}}"#,
            ),
        ] {
            assert_eq!(serde_json::to_string(&audience).unwrap(), stored);
            assert_eq!(serde_json::from_str::<Audience>(stored).unwrap(), audience);
        }
        for unreadable in [
            r#""people""#,
            r#"{"people":{"emails":[],"groups":[],"members":[]}}"#,
            r#"{"people":{"emails":["bob"],"groups":[],"members":[]}}"#,
            r#"{"people":{"emails":[],"groups":[""],"members":[]}}"#,
            r#"{"people":{"emails":[],"groups":[],"members":["Eve"]}}"#,
        ] {
            assert!(
                serde_json::from_str::<Audience>(unreadable).is_err(),
                "{unreadable}"
            );
        }
    }

    fn invalid<T: Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("{other:?}"),
        }
    }

    fn port(text: &str) -> Port {
        Port::parse(text).unwrap()
    }

    fn hostname(port: &str, name: &str) -> Exposure {
        Exposure::Hostname {
            port: self::port(port),
            origin: Origin::Http,
            audience: Audience::OnlyMe,
            hostname: Hostname::parse(name).unwrap(),
            pending: true,
            audience_pending: false,
            removing: false,
        }
    }

    fn private(port: &str) -> Exposure {
        Exposure::Private {
            port: self::port(port),
            pending: true,
            removing: false,
        }
    }

    #[test]
    fn nothing_is_exposed_by_default() {
        assert_eq!(
            Exposures::default(),
            Exposures {
                tunnel: None,
                private_address: None,
                ingress_version: 0,
                ingress_pending: false,
                ports: Vec::new(),
            }
        );
    }

    #[test]
    fn exposures_keep_their_ports_in_port_order() {
        let mut exposures = Exposures::default();
        for exposure in [
            hostname("8080/tcp", "adam.corral.example"),
            private("53/udp"),
            private("8080/udp"),
            hostname("3000/tcp", "docs.corral.example"),
        ] {
            exposures.expose(exposure).unwrap();
        }
        let ports: Vec<String> = exposures
            .ports
            .iter()
            .map(|exposure| exposure.port().to_string())
            .collect();
        assert_eq!(ports, ["53/udp", "3000/tcp", "8080/tcp", "8080/udp"]);
    }

    #[test]
    fn a_port_is_exposed_at_most_once() {
        let mut exposures = Exposures::default();
        exposures
            .expose(hostname("8080/tcp", "adam.corral.example"))
            .unwrap();
        for twice in [
            private("8080/tcp"),
            hostname("8080/tcp", "other.corral.example"),
        ] {
            assert_eq!(
                invalid(exposures.expose(twice)),
                "port 8080/tcp is already exposed"
            );
        }
        exposures.expose(private("8080/udp")).unwrap();
        assert_eq!(exposures.ports.len(), 2);
    }

    #[test]
    fn a_sandbox_exposes_at_most_16_ports() {
        let mut exposures = Exposures::default();
        for number in 1..=16 {
            exposures
                .expose(private(&format!("{}/tcp", 9000 + number)))
                .unwrap();
        }
        assert_eq!(
            invalid(exposures.expose(private("9100/tcp"))),
            "a sandbox exposes at most 16 ports"
        );
        assert_eq!(exposures.ports.len(), 16);
    }

    #[test]
    fn a_public_hostname_needs_a_tcp_port() {
        let mut exposures = Exposures::default();
        assert_eq!(
            invalid(exposures.expose(hostname("53/udp", "dns.corral.example"))),
            "a public hostname needs a tcp port"
        );
        exposures.expose(private("53/udp")).unwrap();
        assert_eq!(exposures.ports, [private("53/udp")]);
    }

    #[test]
    fn the_ssh_port_is_never_exposed() {
        for protocol in [Protocol::Tcp, Protocol::Udp] {
            assert_eq!(
                invalid(Port::new(22, protocol)),
                "port 22 is the sandbox's SSH port"
            );
        }
    }
}
