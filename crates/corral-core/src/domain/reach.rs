use std::fmt;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{Error, Result};

const SSH: u16 = 22;
const MAX_PORTS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
}

impl Protocol {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "tcp" => Some(Self::Tcp),
            "udp" => Some(Self::Udp),
            _ => None,
        }
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        })
    }
}

/// A port a sandbox listens on, written `8080/tcp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(try_from = "PortInput")]
pub struct Port {
    number: u16,
    protocol: Protocol,
}

#[derive(Deserialize)]
struct PortInput {
    number: u16,
    protocol: Protocol,
}

impl TryFrom<PortInput> for Port {
    type Error = Error;

    fn try_from(input: PortInput) -> Result<Self> {
        Self::new(input.number, input.protocol)
    }
}

impl Port {
    pub fn new(number: u16, protocol: Protocol) -> Result<Self> {
        match number {
            0 => Err(out_of_range(&format!("0/{protocol}"))),
            SSH => Err(Error::Invalid(format!(
                "port {SSH} is the sandbox's SSH port"
            ))),
            _ => Ok(Self { number, protocol }),
        }
    }

    /// Reads only the text `Display` writes.
    pub fn parse(text: &str) -> Result<Self> {
        let unwritten = || {
            Error::Invalid(format!(
                "port {text:?} must be a number and tcp or udp, such as 8080/tcp"
            ))
        };
        let (number, protocol) = text.split_once('/').ok_or_else(unwritten)?;
        let protocol = Protocol::parse(protocol).ok_or_else(unwritten)?;
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(unwritten());
        }
        let number = number.parse().map_err(|_| out_of_range(text))?;
        let port = Self::new(number, protocol)?;
        if port.to_string() == text {
            Ok(port)
        } else {
            Err(unwritten())
        }
    }

    #[must_use]
    pub fn number(self) -> u16 {
        self.number
    }

    #[must_use]
    pub fn protocol(self) -> Protocol {
        self.protocol
    }
}

impl fmt::Display for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.number, self.protocol)
    }
}

fn out_of_range(port: &str) -> Error {
    Error::Invalid(format!("port {port} must be from 1 to 65535"))
}

pub(crate) fn refuse_repeated(ports: &[Port]) -> Result<()> {
    let twice = ports
        .iter()
        .enumerate()
        .find(|(index, port)| ports[..*index].contains(port));
    match twice {
        Some((_, port)) => Err(Error::Invalid(format!("port {port} is listed twice"))),
        None => Ok(()),
    }
}

/// The ports a sandbox asks to be reached on, at an address of the home network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(try_from = "ReachInput")]
pub struct ReachRequest {
    ports: Vec<Port>,
}

#[derive(Deserialize)]
struct ReachInput {
    ports: Vec<Port>,
}

impl TryFrom<ReachInput> for ReachRequest {
    type Error = Error;

    fn try_from(input: ReachInput) -> Result<Self> {
        Self::new(input.ports)
    }
}

impl ReachRequest {
    pub fn new(ports: Vec<Port>) -> Result<Self> {
        if ports.is_empty() {
            return Err(Error::Invalid("a reach needs at least one port".to_owned()));
        }
        if ports.len() > MAX_PORTS {
            return Err(Error::Invalid(format!(
                "a reach lists at most {MAX_PORTS} ports"
            )));
        }
        refuse_repeated(&ports)?;
        Ok(Self { ports })
    }

    #[must_use]
    pub fn ports(&self) -> &[Port] {
        &self.ports
    }
}

/// What an engine reports of the reach in force: the address, once the platform assigned one,
/// and the ports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reached {
    pub address: Option<IpAddr>,
    pub ports: Vec<Port>,
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;

    use super::{Port, Protocol, ReachRequest};
    use crate::{Error, Result};

    fn invalid<T: Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("{other:?}"),
        }
    }

    fn port(text: &str) -> Port {
        Port::parse(text).unwrap()
    }

    #[test]
    fn a_port_reads_back_from_its_text() {
        for (text, number, protocol) in [
            ("8080/tcp", 8080, Protocol::Tcp),
            ("53/udp", 53, Protocol::Udp),
            ("1/tcp", 1, Protocol::Tcp),
            ("65535/udp", 65535, Protocol::Udp),
        ] {
            let port = port(text);
            assert_eq!(
                (port.number(), port.protocol()),
                (number, protocol),
                "{text}"
            );
            assert_eq!(port.to_string(), text);
            assert_eq!(Port::new(number, protocol).unwrap(), port);
        }
    }

    #[test]
    fn a_port_is_written_only_one_way() {
        for text in [
            "8080",
            "8080/",
            "/tcp",
            "8080/TCP",
            "8080/sctp",
            "tcp/8080",
            "08080/tcp",
            "+8080/tcp",
            " 8080/tcp",
            "8080/tcp/udp",
            "",
        ] {
            assert_eq!(
                invalid(Port::parse(text)),
                format!("port {text:?} must be a number and tcp or udp, such as 8080/tcp")
            );
        }
    }

    #[test]
    fn a_port_is_from_1_to_65535_and_never_the_ssh_port() {
        for (text, message) in [
            ("0/tcp", "port 0/tcp must be from 1 to 65535"),
            ("65536/udp", "port 65536/udp must be from 1 to 65535"),
            (
                "99999999999/tcp",
                "port 99999999999/tcp must be from 1 to 65535",
            ),
            ("22/tcp", "port 22 is the sandbox's SSH port"),
            ("22/udp", "port 22 is the sandbox's SSH port"),
        ] {
            assert_eq!(invalid(Port::parse(text)), message);
        }
        assert_eq!(
            invalid(Port::new(0, Protocol::Udp)),
            "port 0/udp must be from 1 to 65535"
        );
        assert_eq!(
            invalid(Port::new(22, Protocol::Tcp)),
            "port 22 is the sandbox's SSH port"
        );
    }

    #[test]
    fn a_protocol_serializes_lowercase() {
        for (protocol, text) in [(Protocol::Tcp, r#""tcp""#), (Protocol::Udp, r#""udp""#)] {
            assert_eq!(serde_json::to_string(&protocol).unwrap(), text);
            assert_eq!(serde_json::from_str::<Protocol>(text).unwrap(), protocol);
        }
        assert!(serde_json::from_str::<Protocol>(r#""TCP""#).is_err());
    }

    #[test]
    fn a_reach_reads_from_json_through_its_rules() {
        let json = r#"{"ports": [{"number": 8080, "protocol": "tcp"}, {"number": 53, "protocol": "udp"}]}"#;
        let reach: ReachRequest = serde_json::from_str(json).unwrap();
        assert_eq!(reach.ports(), [port("8080/tcp"), port("53/udp")]);
        assert_eq!(
            serde_json::to_value(reach.ports()[0]).unwrap(),
            serde_json::json!({ "number": 8080, "protocol": "tcp" })
        );
        for (json, message) in [
            (
                r#"{"ports": [{"number": 22, "protocol": "tcp"}]}"#,
                "port 22 is the sandbox's SSH port",
            ),
            (r#"{"ports": []}"#, "a reach needs at least one port"),
            (
                r#"{"ports": [{"number": 80, "protocol": "tcp"}, {"number": 80, "protocol": "tcp"}]}"#,
                "port 80/tcp is listed twice",
            ),
        ] {
            let refused = serde_json::from_str::<ReachRequest>(json).unwrap_err();
            assert!(refused.to_string().contains(message), "{refused}");
        }
    }

    #[test]
    fn a_reach_keeps_its_ports_in_order() {
        let ports = vec![port("8080/tcp"), port("53/udp"), port("8080/udp")];
        assert_eq!(ReachRequest::new(ports.clone()).unwrap().ports(), ports);
        let most: Vec<Port> = (1..=16)
            .map(|n| port(&format!("{}/tcp", 8000 + n)))
            .collect();
        assert_eq!(ReachRequest::new(most.clone()).unwrap().ports(), most);
    }

    #[test]
    fn a_reach_refuses_no_port_too_many_and_a_port_twice() {
        assert_eq!(
            invalid(ReachRequest::new(Vec::new())),
            "a reach needs at least one port"
        );
        let too_many = (1..=17)
            .map(|n| port(&format!("{}/tcp", 8000 + n)))
            .collect();
        assert_eq!(
            invalid(ReachRequest::new(too_many)),
            "a reach lists at most 16 ports"
        );
        assert_eq!(
            invalid(ReachRequest::new(vec![
                port("8080/tcp"),
                port("53/udp"),
                port("8080/tcp"),
            ])),
            "port 8080/tcp is listed twice"
        );
    }
}
