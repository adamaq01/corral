use std::fmt;

use serde::Serialize;

use crate::first_start::Part;

pub const USAGE: &str = "\
corral acts on the Corral sandbox it runs in.

Usage:
  corral status                   Show this sandbox and its state
  corral reach                    Show this sandbox's address on the home network and its ports,
                                  and what it exposes
  corral expose <port>[/tcp|/udp] [--private] [--https [--insecure]] [--only-me | --anyone | --share <who>[,<who>...]]
                                  Expose a port at a public hostname that only you may open, or
                                  anyone with --anyone, or you and the people --share names, each
                                  an email address, group:<name> or @<handle> for a member. On a
                                  port already at a public hostname, --only-me, --anyone and
                                  --share change who may open it. --https when the port serves
                                  HTTPS, with --insecure when its certificate is self-signed. With
                                  --private, expose it at this sandbox's private address instead,
                                  which you reach through WARP. A port is tcp unless it says /udp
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
    let unknown = || format!("unknown arguments: {}", args.join(" "));
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["status"] => Ok(Command::Status),
        ["reach"] => Ok(Command::Reach),
        ["expose", port, rest @ ..] => {
            let (flags, shared) = expose_flags(rest).ok_or_else(unknown)?;
            Ok(Command::Expose(
                Port::parse(port)?,
                expose_how(&flags, &shared)?,
            ))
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
        _ => Err(unknown()),
    }
}

const EXPOSE_FLAGS: [&str; 5] = [
    "--private",
    "--https",
    "--insecure",
    "--only-me",
    "--anyone",
];

/// The flags of `corral expose`, and the lists each `--share` names, or `None` for a word it
/// does not take.
fn expose_flags<'a>(words: &[&'a str]) -> Option<(Vec<&'a str>, Vec<&'a str>)> {
    let mut flags = Vec::new();
    let mut shared = Vec::new();
    let mut words = words.iter().copied();
    while let Some(word) = words.next() {
        if word == "--share" {
            shared.push(words.next()?);
        } else if let Some(listed) = word.strip_prefix("--share=") {
            shared.push(listed);
        } else if EXPOSE_FLAGS.contains(&word) {
            flags.push(word);
        } else {
            return None;
        }
    }
    Some((flags, shared))
}

fn expose_how(flags: &[&str], shared: &[&str]) -> Result<ExposeHow, String> {
    let given = |flag: &str| flags.contains(&flag);
    if given("--private") {
        return if ["--https", "--insecure", "--only-me", "--anyone"]
            .into_iter()
            .any(given)
            || !shared.is_empty()
        {
            Err(
                "a private port takes no --https, --insecure, --only-me, --anyone or --share"
                    .to_owned(),
            )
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
    let audience = match (given("--only-me"), given("--anyone"), !shared.is_empty()) {
        (false, false, false) => None,
        (true, false, false) => Some(Audience::OnlyMe),
        (false, true, false) => Some(Audience::Anyone),
        (false, false, true) => Some(Audience::People(Share::parse(shared)?)),
        _ => return Err("give only one of --only-me, --anyone and --share".to_owned()),
    };
    Ok(ExposeHow::Hostname { origin, audience })
}

/// How `corral expose` exposes a port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExposeHow {
    /// At a public hostname, to the audience a flag names, or to "Only me" at a first exposure
    /// when none does.
    Hostname {
        origin: Origin,
        audience: Option<Audience>,
    },
    /// At the sandbox's private address, through WARP.
    Private,
}

/// Who may open a public hostname, in the shape Corral's API takes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "audience", content = "share", rename_all = "kebab-case")]
pub enum Audience {
    OnlyMe,
    People(Share),
    Anyone,
}

impl Audience {
    /// Who may open the hostname, as `corral expose` says it.
    pub fn who(&self) -> &'static str {
        match self {
            Self::OnlyMe => "you",
            Self::People(_) => "the people you named",
            Self::Anyone => "anyone",
        }
    }
}

/// Who a "People" hostname is shared with besides its owner, as `--share` names them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Share {
    pub emails: Vec<String>,
    pub groups: Vec<String>,
    pub members: Vec<String>,
}

impl Share {
    /// Reads lists such as `bob@example.com,group:family,@eve`, leaving the rules of each address,
    /// group and handle to Corral.
    fn parse(lists: &[&str]) -> Result<Self, String> {
        let mut share = Self::default();
        for who in lists.iter().flat_map(|list| list.split(',')) {
            match (who.strip_prefix("group:"), who.strip_prefix('@')) {
                (Some(group), _) if !group.is_empty() => share.groups.push(group.to_owned()),
                (None, Some(handle)) if !handle.is_empty() => share.members.push(handle.to_owned()),
                (None, None) if who.contains('@') => share.emails.push(who.to_owned()),
                _ => {
                    return Err(format!(
                        "--share takes an email address, group:<name> or @<handle>, not {who:?}"
                    ));
                }
            }
        }
        Ok(share)
    }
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
    use super::{Audience, Command, ExposeHow, Origin, Port, Protocol, Share, USAGE, parse};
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

    fn http_to(audience: Option<Audience>) -> ExposeHow {
        ExposeHow::Hostname {
            origin: Origin::Http,
            audience,
        }
    }

    #[test]
    fn expose_and_unexpose_take_a_port_that_is_tcp_unless_it_says_udp() {
        let unsaid = http_to(None);
        for (line, command) in [
            ("expose 8080", Command::Expose(tcp(8080), unsaid.clone())),
            (
                "expose 8080/tcp",
                Command::Expose(tcp(8080), unsaid.clone()),
            ),
            ("expose 53/udp", Command::Expose(udp(53), unsaid)),
            (
                "expose 8443 --https",
                Command::Expose(
                    tcp(8443),
                    ExposeHow::Hostname {
                        origin: Origin::Https { insecure: false },
                        audience: None,
                    },
                ),
            ),
            (
                "expose 8443 --anyone --insecure --https",
                Command::Expose(
                    tcp(8443),
                    ExposeHow::Hostname {
                        origin: Origin::Https { insecure: true },
                        audience: Some(Audience::Anyone),
                    },
                ),
            ),
            (
                "expose 3000 --anyone",
                Command::Expose(tcp(3000), http_to(Some(Audience::Anyone))),
            ),
            (
                "expose 3000 --only-me",
                Command::Expose(tcp(3000), http_to(Some(Audience::OnlyMe))),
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
            "corral expose <port>[/tcp|/udp] [--private] [--https [--insecure]] \
             [--only-me | --anyone | --share <who>[,<who>...]]\n",
            "corral unexpose <port>[/tcp|/udp]\n",
        ] {
            assert!(USAGE.contains(usage), "{usage}");
        }
    }

    #[test]
    fn share_parses_emails_groups_and_members() {
        let family = Share {
            emails: vec!["bob@example.com".to_owned()],
            groups: vec!["family".to_owned()],
            members: vec!["eve".to_owned()],
        };
        for line in [
            "expose 8080 --share bob@example.com,group:family,@eve",
            "expose 8080 --share=@eve,group:family,bob@example.com",
            "expose 8080 --share group:family --share @eve,bob@example.com",
        ] {
            let people = http_to(Some(Audience::People(family.clone())));
            assert_eq!(
                parsed(line),
                Ok(Command::Expose(tcp(8080), people)),
                "{line}"
            );
        }
        assert_eq!(
            parsed("expose 8443/tcp --https --share @eve"),
            Ok(Command::Expose(
                tcp(8443),
                ExposeHow::Hostname {
                    origin: Origin::Https { insecure: false },
                    audience: Some(Audience::People(Share {
                        members: vec!["eve".to_owned()],
                        ..Share::default()
                    })),
                },
            ))
        );
    }

    #[test]
    fn expose_refuses_what_does_not_go_together() {
        for flags in [
            "--https",
            "--insecure",
            "--only-me",
            "--anyone",
            "--share @eve",
        ] {
            assert_eq!(
                parsed(&format!("expose 5432 --private {flags}")),
                Err(
                    "a private port takes no --https, --insecure, --only-me, --anyone or --share"
                        .to_owned()
                ),
                "{flags}"
            );
        }
        for flags in [
            "--only-me --anyone",
            "--anyone --share @eve",
            "--share bob@example.com --only-me",
            "--only-me --anyone --share @eve",
        ] {
            assert_eq!(
                parsed(&format!("expose 8080 {flags}")),
                Err("give only one of --only-me, --anyone and --share".to_owned()),
                "{flags}"
            );
        }
        for (listed, unreadable) in [
            ("family", "family"),
            ("bob@example.com,family", "family"),
            ("group:", "group:"),
            ("@", "@"),
            ("@eve,", ""),
            ("--anyone", "--anyone"),
        ] {
            assert_eq!(
                parsed(&format!("expose 8080 --share {listed}")),
                Err(format!(
                    "--share takes an email address, group:<name> or @<handle>, not \
                     \"{unreadable}\""
                )),
                "{listed}"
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
            "expose 8080 --share",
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
