use std::fmt;

use serde::Serialize;

use crate::first_start::Part;

pub const USAGE: &str = "\
corral acts on the Corral sandbox it runs in.

Usage:
  corral status                   Show this sandbox and its state
  corral reach                    Show this sandbox's address on the home network and its ports,
                                  and what it exposes
  corral expose <port>[/tcp|/udp] [--private] [--https [--insecure]] [--anyone]
                                  Expose a port at a public hostname that only you may open, or
                                  anyone with --anyone; --https when the port serves HTTPS, with
                                  --insecure when its certificate is self-signed. With --private,
                                  expose it at this sandbox's private address instead, which you
                                  reach through WARP. A port is tcp unless it says /udp
  corral unexpose <port>[/tcp|/udp]
                                  Unexpose a port
  corral restart                  Restart this sandbox, which ends this session
  corral sleep                    Put this sandbox to sleep, which ends this session; connecting
                                  again wakes it
  corral delete --confirm <name>  Put this sandbox to sleep now and delete it with its home
                                  after a grace period, once you turn it on in your Account
  corral help                     Show this help";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Status,
    Reach,
    Expose(Port, ExposeHow),
    Unexpose(Port),
    Restart,
    Sleep,
    /// With the name typed to confirm, if any.
    Delete(Option<String>),
    /// Run by `corral-init` at the sandbox's first start, one part at a time.
    FirstStart(Part),
    /// Run by `corral-init` at each start, after the home files.
    AgentsApply,
    /// Run by the engine in the connector's container beside the sandbox.
    Connector,
    Help,
}

pub fn parse(args: &[String]) -> Result<Command, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["status"] => Ok(Command::Status),
        ["reach"] => Ok(Command::Reach),
        ["expose", port, flags @ ..] if flags.iter().all(|flag| EXPOSE_FLAGS.contains(flag)) => {
            Ok(Command::Expose(Port::parse(port)?, expose_how(flags)?))
        }
        ["unexpose", port] => Ok(Command::Unexpose(Port::parse(port)?)),
        ["restart"] => Ok(Command::Restart),
        ["sleep" | "stop"] => Ok(Command::Sleep),
        ["first-start", "dotfiles"] => Ok(Command::FirstStart(Part::Dotfiles)),
        ["first-start", "repository"] => Ok(Command::FirstStart(Part::Repository)),
        ["agents-apply"] => Ok(Command::AgentsApply),
        ["connector"] => Ok(Command::Connector),
        ["delete"] => Ok(Command::Delete(None)),
        ["delete", "--confirm", name] => Ok(Command::Delete(Some((*name).to_owned()))),
        ["delete", confirm] if confirm.starts_with("--confirm=") => Ok(Command::Delete(Some(
            confirm.trim_start_matches("--confirm=").to_owned(),
        ))),
        [] | ["help" | "--help" | "-h"] => Ok(Command::Help),
        _ => Err(format!("unknown arguments: {}", args.join(" "))),
    }
}

const EXPOSE_FLAGS: [&str; 4] = ["--private", "--https", "--insecure", "--anyone"];

fn expose_how(flags: &[&str]) -> Result<ExposeHow, String> {
    let given = |flag: &str| flags.contains(&flag);
    if given("--private") {
        return if ["--https", "--insecure", "--anyone"].into_iter().any(given) {
            Err("a private port takes no --https, --insecure or --anyone".to_owned())
        } else {
            Ok(ExposeHow::Private)
        };
    }
    let origin = match (given("--https"), given("--insecure")) {
        (true, insecure) => Origin::Https { insecure },
        (false, false) => Origin::Http,
        (false, true) => {
            return Err(
                "--insecure goes with --https, for a port whose certificate is self-signed"
                    .to_owned(),
            );
        }
    };
    Ok(ExposeHow::Hostname {
        origin,
        anyone: given("--anyone"),
    })
}

/// How `corral expose` exposes a port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExposeHow {
    /// At a public hostname, which only the sandbox's owner may open unless `anyone`.
    Hostname { origin: Origin, anyone: bool },
    /// At the sandbox's private address, through WARP.
    Private,
}

/// What a port at a public hostname serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Http,
    /// With `insecure`, its certificate goes unchecked.
    Https {
        insecure: bool,
    },
}

/// A port of the sandbox, in the shape Corral's API takes and answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Port {
    pub number: u16,
    pub protocol: Protocol,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
}

impl Port {
    /// Reads `8080`, `8080/tcp` or `53/udp`.
    fn parse(text: &str) -> Result<Self, String> {
        let unwritten =
            || format!("port {text:?} must be a number from 1 to 65535, such as 8080 or 53/udp");
        let (number, protocol) = match text.split_once('/') {
            None => (text, Protocol::Tcp),
            Some((number, "tcp")) => (number, Protocol::Tcp),
            Some((number, "udp")) => (number, Protocol::Udp),
            Some(_) => return Err(unwritten()),
        };
        if !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(unwritten());
        }
        match number.parse() {
            Ok(0) | Err(_) => Err(unwritten()),
            Ok(number) => Ok(Self { number, protocol }),
        }
    }
}

impl fmt::Display for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let protocol = match self.protocol {
            Protocol::Tcp => "tcp",
            Protocol::Udp => "udp",
        };
        write!(f, "{}/{protocol}", self.number)
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, ExposeHow, Origin, Port, Protocol, USAGE, parse};
    use crate::first_start::Part;

    fn tcp(number: u16) -> Port {
        Port {
            number,
            protocol: Protocol::Tcp,
        }
    }

    fn udp(number: u16) -> Port {
        Port {
            number,
            protocol: Protocol::Udp,
        }
    }

    #[test]
    fn expose_and_unexpose_take_a_port_that_is_tcp_unless_it_says_udp() {
        let only_me = ExposeHow::Hostname {
            origin: Origin::Http,
            anyone: false,
        };
        for (line, command) in [
            ("expose 8080", Command::Expose(tcp(8080), only_me)),
            ("expose 8080/tcp", Command::Expose(tcp(8080), only_me)),
            ("expose 53/udp", Command::Expose(udp(53), only_me)),
            (
                "expose 8443 --https",
                Command::Expose(
                    tcp(8443),
                    ExposeHow::Hostname {
                        origin: Origin::Https { insecure: false },
                        anyone: false,
                    },
                ),
            ),
            (
                "expose 8443 --anyone --insecure --https",
                Command::Expose(
                    tcp(8443),
                    ExposeHow::Hostname {
                        origin: Origin::Https { insecure: true },
                        anyone: true,
                    },
                ),
            ),
            (
                "expose 3000 --anyone",
                Command::Expose(
                    tcp(3000),
                    ExposeHow::Hostname {
                        origin: Origin::Http,
                        anyone: true,
                    },
                ),
            ),
            (
                "expose 5432 --private",
                Command::Expose(tcp(5432), ExposeHow::Private),
            ),
            (
                "expose 53/udp --private",
                Command::Expose(udp(53), ExposeHow::Private),
            ),
            ("unexpose 8080", Command::Unexpose(tcp(8080))),
            ("unexpose 53/udp", Command::Unexpose(udp(53))),
        ] {
            assert_eq!(parsed(line), Ok(command), "{line}");
        }
        for usage in [
            "corral expose <port>[/tcp|/udp] [--private] [--https [--insecure]] [--anyone]\n",
            "corral unexpose <port>[/tcp|/udp]\n",
        ] {
            assert!(USAGE.contains(usage), "{usage}");
        }
    }

    #[test]
    fn expose_refuses_what_does_not_go_together() {
        for flag in ["--https", "--insecure", "--anyone"] {
            assert_eq!(
                parsed(&format!("expose 5432 --private {flag}")),
                Err("a private port takes no --https, --insecure or --anyone".to_owned())
            );
        }
        assert_eq!(
            parsed("expose 8443 --insecure"),
            Err(
                "--insecure goes with --https, for a port whose certificate is self-signed"
                    .to_owned()
            )
        );
        for port in ["0", "65536", "http", "+80", "8080/sctp", "8080/", "/tcp"] {
            for verb in ["expose", "unexpose"] {
                assert_eq!(
                    parsed(&format!("{verb} {port}")),
                    Err(format!(
                        "port \"{port}\" must be a number from 1 to 65535, such as 8080 or 53/udp"
                    ))
                );
            }
        }
        for wrong in [
            "expose",
            "unexpose",
            "expose 8080 --public",
            "expose 8080 8081",
            "unexpose 8080 --private",
            "unexpose 8080 8081",
        ] {
            assert!(
                parsed(wrong)
                    .unwrap_err()
                    .starts_with("unknown arguments: "),
                "{wrong}"
            );
        }
    }

    fn parsed(line: &str) -> Result<Command, String> {
        let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        parse(&args)
    }

    #[test]
    fn each_command_and_its_arguments() {
        assert_eq!(parsed("status"), Ok(Command::Status));
        assert_eq!(parsed("reach"), Ok(Command::Reach));
        assert_eq!(parsed("restart"), Ok(Command::Restart));
        assert_eq!(parsed("sleep"), Ok(Command::Sleep));
        assert_eq!(parsed("stop"), Ok(Command::Sleep));
        assert_eq!(parsed("delete"), Ok(Command::Delete(None)));
        for confirmed in ["delete --confirm main", "delete --confirm=main"] {
            assert_eq!(
                parsed(confirmed),
                Ok(Command::Delete(Some("main".to_owned())))
            );
        }
        for help in ["", "help", "--help", "-h"] {
            assert_eq!(parsed(help), Ok(Command::Help));
        }
        assert_eq!(
            parsed("first-start dotfiles"),
            Ok(Command::FirstStart(Part::Dotfiles))
        );
        assert_eq!(
            parsed("first-start repository"),
            Ok(Command::FirstStart(Part::Repository))
        );
        assert_eq!(parsed("agents-apply"), Ok(Command::AgentsApply));
        assert_eq!(parsed("connector"), Ok(Command::Connector));
        for wrong in [
            "keep-awake 4h",
            "keep-awake off",
            "start",
            "sleep now",
            "stop now",
            "delete main",
            "delete --confirm",
            "status -v",
            "reach now",
            "first-start",
            "first-start home",
            "connector now",
        ] {
            assert!(parsed(wrong).is_err(), "{wrong}");
        }
    }
}
