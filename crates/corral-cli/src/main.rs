//! `corral`, in a sandbox: acts on that sandbox through Corral's API, with the token Corral wrote
//! into the home at the sandbox's start. Beside a sandbox, `corral connector` runs its tunnel.

mod agents;
mod client;
mod command;
mod connector;
mod first_start;
mod notices;
mod sandbox_file;
mod session_env;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{Value, json};

use crate::client::{Client, Corral};
use crate::command::{Audience, Command, ExposeHow, Origin, Port, USAGE};
use crate::sandbox_file::{Repository, SandboxFile};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match command::parse(&args) {
        Ok(Command::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(command) => command,
        Err(message) => {
            eprintln!("corral: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    match command {
        Command::FirstStart(part) => {
            let path = std::env::var_os("PATH").unwrap_or_default();
            first_start::run(part, &home, &path, first_start::TIMEOUT);
            return ExitCode::SUCCESS;
        }
        Command::AgentsApply => {
            for notice in agents::apply(&home, Path::new(session_env::PATH)) {
                if let Err(error) = notices::append(&home, &notice) {
                    eprintln!("corral agents-apply: cannot add to the notices ({error}): {notice}");
                }
            }
            return ExitCode::SUCCESS;
        }
        Command::Connector => {
            let path = std::env::var_os("PATH").unwrap_or_default();
            return connector::run(Path::new(connector::FILE), &path);
        }
        _ => {}
    }
    let outcome = SandboxFile::read(&home)
        .and_then(|file| run(&command, &file, &Client::new(&file)))
        .map(|text| match command {
            Command::Status => with_notices(text, &notices::read(&home)),
            _ => text,
        });
    match outcome {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("corral: {message}");
            ExitCode::FAILURE
        }
    }
}

/// What to tell the person once the command is done, or why it failed.
fn run(command: &Command, file: &SandboxFile, corral: &impl Corral) -> Result<String, String> {
    let name = &file.sandbox;
    match command {
        Command::Status => {
            let reply = expect(corral.get("/api/sandbox")?, 200)?;
            Ok(status(&reply, file.repository.as_ref()))
        }
        Command::Restart => {
            expect(corral.post("/api/sandbox/restart", &json!({}))?, 202)?;
            Ok(format!(
                "Corral accepted the restart of {name}. This session ends as the sandbox \
                 restarts; connect again in a moment."
            ))
        }
        Command::Sleep => {
            expect(corral.post("/api/sandbox/sleep", &json!({}))?, 202)?;
            Ok(format!(
                "{name} goes to sleep now, which ends this session. Connecting again wakes it."
            ))
        }
        Command::Delete(None) => Err(format!(
            "corral delete puts {name} to sleep now and deletes it, with everything in its home, \
             after a grace period. To go ahead, run: corral delete --confirm {name}"
        )),
        Command::Delete(Some(typed)) => {
            let reply = expect(
                corral.post("/api/sandbox/delete", &json!({ "confirm": typed }))?,
                202,
            )?;
            let at = reply["deleteAt"]
                .as_str()
                .unwrap_or("the end of the grace period");
            Ok(format!(
                "{name} goes to sleep now and is deleted at {at}. Until then, cancel the deletion \
                 on its page: {}/sandboxes/{name}",
                file.web.trim_end_matches('/')
            ))
        }
        Command::Reach => {
            let reply = expect(corral.get("/api/sandbox")?, 200)?;
            let lines = reached(&reply);
            Ok(if lines.is_empty() {
                "No reach".to_owned()
            } else {
                lines.join("\n")
            })
        }
        Command::Expose(port, how) => expose(corral, *port, how),
        Command::Unexpose(port) => {
            expect(corral.delete(&exposed_path(*port))?, 200)?;
            Ok(format!("Unexposed {port}"))
        }
        Command::Help | Command::FirstStart(_) | Command::AgentsApply | Command::Connector => {
            Ok(USAGE.to_owned())
        }
    }
}

/// Exposes `port`, or changes who may open it when it is already at a public hostname and `how`
/// names an audience, which then takes no `--https`.
fn expose(corral: &impl Corral, port: Port, how: &ExposeHow) -> Result<String, String> {
    if let ExposeHow::Hostname {
        origin,
        audience: Some(audience),
    } = how
    {
        let sandbox = expect(corral.get("/api/sandbox")?, 200)?;
        if exposure_of(&sandbox, port)["kind"] == "hostname" {
            if matches!(origin, Origin::Https { .. }) {
                return Err(
                    "--https and --insecure set how a port is exposed; to change who may \
                     open an exposed port, give only --only-me, --anyone or --share"
                        .to_owned(),
                );
            }
            let path = format!("{}/audience", exposed_path(port));
            expect(corral.put(&path, &json!(audience))?, 200)?;
            return Ok(format!("{port} is now open to {}", audience.who()));
        }
    }
    let reply = expect(
        corral.post("/api/sandbox/expose", &expose_change(port, how))?,
        200,
    )?;
    Ok(exposed(&reply, port, how))
}

fn exposed_path(port: Port) -> String {
    format!("/api/sandbox/expose/{}", port.to_string().replace('/', "-"))
}

/// The status, then what the last start has to tell, such as a home file it could not write.
fn with_notices(status: String, notices: &[String]) -> String {
    if notices.is_empty() {
        return status;
    }
    let listed: Vec<String> = notices.iter().map(|notice| format!("  {notice}")).collect();
    format!("{status}\n\nAt the last start:\n{}", listed.join("\n"))
}

fn expect(reply: client::Reply, status: u16) -> Result<Value, String> {
    if reply.status == status {
        Ok(reply.body)
    } else {
        Err(reply.error())
    }
}

fn labelled(label: &str, value: &str) -> String {
    format!("{label:<10}  {value}")
}

fn status(sandbox: &Value, repository: Option<&Repository>) -> String {
    let field = |value: &Value| value.as_str().unwrap_or("?").to_owned();
    let mut lines = vec![
        labelled("Sandbox", &field(&sandbox["ssh"]["username"])),
        labelled("State", &field(&sandbox["state"])),
    ];
    if let Some(repository) = repository {
        let branch = match &repository.branch {
            Some(branch) => format!(", branch {branch}"),
            None => String::new(),
        };
        lines.push(labelled(
            "Repository",
            &format!("{}{branch}", repository.url),
        ));
    }
    lines.push(labelled("Image", &field(&sandbox["image"])));
    lines.push(labelled("Size", &field(&sandbox["size"])));
    lines.extend(reached(sandbox));
    if let Some(at) = sandbox["deleteAt"].as_str() {
        lines.push(labelled(
            "Deletes",
            &format!("at {at}, unless cancelled in the web UI"),
        ));
    }
    lines.join("\n")
}

/// The address and ports the home network reaches the sandbox on, if it has reach. Before any
/// start applied it, the ports are the ones asked for.
fn reach(sandbox: &Value) -> Option<String> {
    let reach = &sandbox["reach"];
    if reach.is_null() {
        return None;
    }
    let listed = |ports: &Value| -> Vec<String> { items(ports).map(written).collect() };
    let mut ports = listed(&reach["ports"]);
    if ports.is_empty() {
        ports = listed(&reach["requested"]);
    }
    let address = reach["address"].as_str().unwrap_or("address pending");
    let restart = if reach["stale"].as_bool() == Some(true) {
        ". Restart to apply your changes: corral restart"
    } else {
        ""
    };
    Some(format!("{address}, ports {}{restart}", ports.join(", ")))
}

/// The `Reach` line when the sandbox has reach, then the `Public` block when it exposes ports:
/// one line for each, where it is reached and, at a public hostname, who may open it, and whether
/// a change of that is still being applied.
fn reached(sandbox: &Value) -> Vec<String> {
    let exposures = &sandbox["exposures"];
    let public = items(&exposures["ports"])
        .enumerate()
        .map(|(index, exposure)| {
            let port = written(&exposure["port"]);
            let at = match exposure["hostname"].as_str() {
                Some(hostname) => {
                    let audience = match exposure["audience"].as_str() {
                        Some("anyone") => "Anyone".to_owned(),
                        Some("people") => {
                            let share = &exposure["share"];
                            let count = ["emails", "groups", "members"]
                                .iter()
                                .map(|kind| items(&share[kind]).count())
                                .sum::<usize>();
                            format!("People ({count})")
                        }
                        _ => "Only me".to_owned(),
                    };
                    let updating = if exposure["audiencePending"] == true {
                        " (being updated)"
                    } else {
                        ""
                    };
                    format!("https://{hostname}, port {port}, {audience}{updating}")
                }
                None => privately(&exposures["privateAddress"], &port),
            };
            let label = if index == 0 { "Public" } else { "" };
            labelled(label, &until_set_up(at, exposure))
        });
    let reach = reach(sandbox).map(|reach| labelled("Reach", &reach));
    reach.into_iter().chain(public).collect()
}

/// Where the port just exposed is reached, as Corral answered the exposing.
fn exposed(sandbox: &Value, port: Port, how: &ExposeHow) -> String {
    let exposure = exposure_of(sandbox, port);
    let at = match (how, exposure["hostname"].as_str()) {
        (ExposeHow::Private, _) => {
            privately(&sandbox["exposures"]["privateAddress"], &port.to_string())
        }
        (ExposeHow::Hostname { .. }, Some(hostname)) => format!("https://{hostname}"),
        (ExposeHow::Hostname { .. }, None) => format!("{port} at a public hostname"),
    };
    until_set_up(at, exposure)
}

/// What the sandbox Corral answered says of `port`, or `null` when it does not expose it.
fn exposure_of(sandbox: &Value, port: Port) -> &Value {
    items(&sandbox["exposures"]["ports"])
        .find(|exposure| exposure["port"] == json!(port))
        .unwrap_or(&Value::Null)
}

/// The body of `POST /api/sandbox/expose`.
fn expose_change(port: Port, how: &ExposeHow) -> Value {
    match how {
        ExposeHow::Private => json!({ "port": port, "kind": "private" }),
        ExposeHow::Hostname { origin, audience } => {
            let mut change = json!(audience.as_ref().unwrap_or(&Audience::OnlyMe));
            change["port"] = json!(port);
            change["kind"] = json!("hostname");
            change["origin"] = json!(match origin {
                Origin::Http => "http",
                Origin::Https { .. } => "https",
            });
            change["insecure"] = json!(matches!(origin, Origin::Https { insecure: true }));
            change
        }
    }
}

/// A port at the sandbox's private address, once it has one.
fn privately(address: &Value, port: &str) -> String {
    match address.as_str() {
        Some(address) => format!("Private: {address}:{port}, through WARP"),
        None => format!("Private: {port}, through WARP"),
    }
}

fn until_set_up(at: String, exposure: &Value) -> String {
    if exposure["pending"] == false {
        at
    } else {
        format!("{at} (being set up)")
    }
}

fn items(list: &Value) -> impl Iterator<Item = &Value> {
    list.as_array().into_iter().flatten()
}

/// A port as Corral's API writes it, such as `8080/tcp`.
fn written(port: &Value) -> String {
    format!(
        "{}/{}",
        port["number"],
        port["protocol"].as_str().unwrap_or("?")
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use serde_json::{Value, json};

    use super::{run, with_notices};
    use crate::client::{Corral, Reply};
    use crate::command::{Audience, Command, ExposeHow, Origin, Port, Protocol, Share};
    use crate::sandbox_file::{Repository, SandboxFile};

    /// Answers each call with the next of its replies, and every call after the last with the
    /// last, and records the calls.
    struct Fake {
        replies: Vec<(u16, Value)>,
        calls: RefCell<Vec<String>>,
    }

    impl Fake {
        fn answering(status: u16, body: Value) -> Self {
            Self::in_turn(vec![(status, body)])
        }

        fn in_turn(replies: Vec<(u16, Value)>) -> Self {
            Self {
                replies,
                calls: RefCell::default(),
            }
        }

        fn reply(&self, call: String) -> Reply {
            let mut calls = self.calls.borrow_mut();
            let (status, body) = self.replies[calls.len().min(self.replies.len() - 1)].clone();
            calls.push(call);
            Reply { status, body }
        }
    }

    impl Corral for Fake {
        fn get(&self, path: &str) -> Result<Reply, String> {
            Ok(self.reply(format!("GET {path}")))
        }

        fn post(&self, path: &str, body: &Value) -> Result<Reply, String> {
            Ok(self.reply(format!("POST {path} {body}")))
        }

        fn put(&self, path: &str, body: &Value) -> Result<Reply, String> {
            Ok(self.reply(format!("PUT {path} {body}")))
        }

        fn delete(&self, path: &str) -> Result<Reply, String> {
            Ok(self.reply(format!("DELETE {path}")))
        }
    }

    fn file() -> SandboxFile {
        SandboxFile {
            api: "http://corral:8080".to_owned(),
            web: "https://corral.example.com/".to_owned(),
            sandbox: "main".to_owned(),
            token: "corral_sbx_1".to_owned(),
            repository: None,
        }
    }

    fn ran(command: &Command, corral: &Fake) -> (Result<String, String>, Vec<String>) {
        ran_in(&file(), command, corral)
    }

    fn ran_in(
        file: &SandboxFile,
        command: &Command,
        corral: &Fake,
    ) -> (Result<String, String>, Vec<String>) {
        let outcome = run(command, file, corral);
        (outcome, corral.calls.borrow().clone())
    }

    #[test]
    fn restart_and_sleep_say_the_session_ends() {
        for (command, path, said) in [
            (
                Command::Restart,
                "/api/sandbox/restart",
                "Corral accepted the restart of main. This session ends as the sandbox restarts; \
                 connect again in a moment.",
            ),
            (
                Command::Sleep,
                "/api/sandbox/sleep",
                "main goes to sleep now, which ends this session. Connecting again wakes it.",
            ),
        ] {
            let (outcome, calls) = ran(&command, &Fake::answering(202, Value::Null));
            assert_eq!(outcome.unwrap(), said);
            assert_eq!(calls, [format!("POST {path} {{}}")]);
        }
    }

    #[test]
    fn status_shows_the_sandbox() {
        let sandbox = json!({
            "ssh": {"username": "main.adam"},
            "state": "running",
            "image": "ubuntu",
            "size": "small",
        });
        let (outcome, calls) = ran(&Command::Status, &Fake::answering(200, sandbox));
        assert_eq!(
            outcome.unwrap(),
            "Sandbox     main.adam\nState       running\nImage       ubuntu\nSize        small"
        );
        assert_eq!(calls, ["GET /api/sandbox"]);
    }

    #[test]
    fn status_names_the_repository_after_the_state() {
        let sandbox = json!({
            "ssh": {"username": "main.adam"},
            "state": "running",
            "image": "ubuntu",
            "size": "small",
        });
        for (branch, line) in [
            (
                Some("main"),
                "Repository  https://github.com/adamaq01/corral.git, branch main",
            ),
            (None, "Repository  https://github.com/adamaq01/corral.git"),
        ] {
            let cloning = SandboxFile {
                repository: Some(Repository {
                    url: "https://github.com/adamaq01/corral.git".to_owned(),
                    branch: branch.map(str::to_owned),
                }),
                ..file()
            };
            let corral = Fake::answering(200, sandbox.clone());
            let (outcome, _) = ran_in(&cloning, &Command::Status, &corral);
            assert_eq!(
                outcome.unwrap(),
                format!(
                    "Sandbox     main.adam\nState       running\n{line}\nImage       ubuntu\n\
                     Size        small"
                )
            );
        }
    }

    fn reach(requested: &[&str], ports: &[&str], address: Option<&str>, stale: bool) -> Value {
        let listed = |ports: &[&str]| -> Vec<Value> {
            ports
                .iter()
                .map(|port| {
                    let (number, protocol) = port.split_once('/').unwrap();
                    json!({"number": number.parse::<u16>().unwrap(), "protocol": protocol})
                })
                .collect()
        };
        json!({
            "requested": (!requested.is_empty()).then(|| listed(requested)),
            "ports": listed(ports),
            "address": address,
            "pending": !requested.is_empty() && address.is_none(),
            "stale": stale,
        })
    }

    fn reaching(reach: &Value) -> Value {
        json!({
            "ssh": {"username": "main.adam"},
            "state": "running",
            "image": "ubuntu",
            "size": "small",
            "deleteAt": "2026-11-23T12:10:00Z",
            "reach": reach,
        })
    }

    #[test]
    fn status_shows_the_reach_after_the_size() {
        let both = ["8080/tcp", "9000/udp"];
        let restart = ". Restart to apply your changes: corral restart";
        for (reach, line) in [
            (
                reach(&both, &both, Some("192.168.2.241"), false),
                "Reach       192.168.2.241, ports 8080/tcp, 9000/udp\n".to_owned(),
            ),
            (
                reach(&["8080/tcp"], &["8080/tcp"], None, false),
                "Reach       address pending, ports 8080/tcp\n".to_owned(),
            ),
            (
                reach(&["8080/tcp"], &[], None, true),
                format!("Reach       address pending, ports 8080/tcp{restart}\n"),
            ),
            (
                reach(&[], &["8080/tcp"], Some("192.168.2.241"), true),
                format!("Reach       192.168.2.241, ports 8080/tcp{restart}\n"),
            ),
            (Value::Null, String::new()),
        ] {
            let (outcome, _) = ran(&Command::Status, &Fake::answering(200, reaching(&reach)));
            assert_eq!(
                outcome.unwrap(),
                format!(
                    "Sandbox     main.adam\nState       running\nImage       ubuntu\n\
                     Size        small\n{line}Deletes     at 2026-11-23T12:10:00Z, unless \
                     cancelled in the web UI"
                )
            );
        }
    }

    #[test]
    fn reach_prints_the_address_and_ports_or_no_reach() {
        let both = ["8080/tcp", "9000/udp"];
        for (reach, said) in [
            (
                reach(&both, &both, Some("192.168.2.241"), false),
                "Reach       192.168.2.241, ports 8080/tcp, 9000/udp",
            ),
            (
                reach(&["8080/tcp"], &["8080/tcp"], None, false),
                "Reach       address pending, ports 8080/tcp",
            ),
            (Value::Null, "No reach"),
        ] {
            let (outcome, calls) = ran(&Command::Reach, &Fake::answering(200, reaching(&reach)));
            assert_eq!(outcome.unwrap(), said);
            assert_eq!(calls, ["GET /api/sandbox"]);
        }
        let (outcome, _) = ran(
            &Command::Reach,
            &Fake::answering(401, json!({"error": "not the token of a running sandbox"})),
        );
        assert_eq!(
            outcome,
            Err("not the token of a running sandbox".to_owned())
        );
    }

    fn at_hostname(number: u16, hostname: &str, audience: &str, pending: bool) -> Value {
        json!({
            "port": {"number": number, "protocol": "tcp"},
            "kind": "hostname",
            "hostname": hostname,
            "origin": "http",
            "insecure": false,
            "audience": audience,
            "pending": pending,
        })
    }

    fn at_private(number: u16, protocol: &str, pending: bool) -> Value {
        json!({
            "port": {"number": number, "protocol": protocol},
            "kind": "private",
            "hostname": null,
            "origin": null,
            "insecure": false,
            "audience": null,
            "pending": pending,
        })
    }

    fn exposing(mut sandbox: Value, ports: Value, private_address: Value) -> Value {
        sandbox["exposures"]["ports"] = ports;
        sandbox["exposures"]["privateAddress"] = private_address;
        sandbox
    }

    fn running() -> Value {
        json!({
            "ssh": {"username": "main.adam"},
            "state": "running",
            "image": "ubuntu",
            "size": "small",
        })
    }

    fn tcp(number: u16) -> Port {
        Port {
            number,
            protocol: Protocol::Tcp,
        }
    }

    fn http_to(audience: Option<Audience>) -> ExposeHow {
        ExposeHow::Hostname {
            origin: Origin::Http,
            audience,
        }
    }

    #[test]
    fn expose_prints_the_hostname() {
        let web = at_hostname(8080, "adam.corral.example", "only-me", false);
        let answer = exposing(running(), json!([web.clone()]), Value::Null);
        let (outcome, calls) = ran(
            &Command::Expose(tcp(8080), http_to(None)),
            &Fake::answering(200, answer),
        );
        assert_eq!(outcome.unwrap(), "https://adam.corral.example");
        assert_eq!(
            calls,
            [
                r#"POST /api/sandbox/expose {"audience":"only-me","insecure":false,"kind":"hostname","origin":"http","port":{"number":8080,"protocol":"tcp"}}"#
            ]
        );

        let anyone = ExposeHow::Hostname {
            origin: Origin::Https { insecure: true },
            audience: Some(Audience::Anyone),
        };
        let https = at_hostname(8443, "k3x9-adam.corral.example", "anyone", true);
        let before = exposing(running(), json!([web.clone()]), Value::Null);
        let answer = exposing(running(), json!([web, https]), Value::Null);
        let (outcome, calls) = ran(
            &Command::Expose(tcp(8443), anyone),
            &Fake::in_turn(vec![(200, before), (200, answer)]),
        );
        assert_eq!(
            outcome.unwrap(),
            "https://k3x9-adam.corral.example (being set up)"
        );
        assert_eq!(
            calls,
            [
                "GET /api/sandbox",
                r#"POST /api/sandbox/expose {"audience":"anyone","insecure":true,"kind":"hostname","origin":"https","port":{"number":8443,"protocol":"tcp"}}"#
            ]
        );

        let unlisted = exposing(running(), json!([]), Value::Null);
        let (outcome, _) = ran(
            &Command::Expose(tcp(8080), http_to(None)),
            &Fake::answering(200, unlisted),
        );
        assert_eq!(
            outcome.unwrap(),
            "8080/tcp at a public hostname (being set up)"
        );

        let twice = Fake::answering(
            400,
            json!({"error": "invalid: port 8080/tcp is already exposed"}),
        );
        let (outcome, calls) = ran(&Command::Expose(tcp(8080), http_to(None)), &twice);
        assert_eq!(
            outcome,
            Err("invalid: port 8080/tcp is already exposed".to_owned())
        );
        assert_eq!(calls.len(), 1, "{calls:?}");
    }

    fn family() -> Share {
        Share {
            emails: vec!["bob@example.com".to_owned()],
            groups: vec!["family".to_owned()],
            members: vec!["eve".to_owned()],
        }
    }

    const FAMILY: &str = r#"{"emails":["bob@example.com"],"groups":["family"],"members":["eve"]}"#;

    #[test]
    fn expose_changes_the_audience_of_an_exposed_port() {
        let exposed = exposing(
            running(),
            json!([at_hostname(8080, "adam.corral.example", "only-me", false)]),
            Value::Null,
        );
        for (audience, body, said) in [
            (
                Audience::Anyone,
                r#"{"audience":"anyone"}"#.to_owned(),
                "8080/tcp is now open to anyone",
            ),
            (
                Audience::People(family()),
                format!(r#"{{"audience":"people","share":{FAMILY}}}"#),
                "8080/tcp is now open to the people you named",
            ),
            (
                Audience::OnlyMe,
                r#"{"audience":"only-me"}"#.to_owned(),
                "8080/tcp is now open to you",
            ),
        ] {
            let corral = Fake::in_turn(vec![(200, exposed.clone()), (200, exposed.clone())]);
            let (outcome, calls) = ran(
                &Command::Expose(tcp(8080), http_to(Some(audience))),
                &corral,
            );
            assert_eq!(outcome.unwrap(), said);
            assert_eq!(
                calls,
                [
                    "GET /api/sandbox".to_owned(),
                    format!("PUT /api/sandbox/expose/8080-tcp/audience {body}"),
                ]
            );
        }

        let shared = exposing(
            running(),
            json!([at_hostname(8080, "adam.corral.example", "people", false)]),
            Value::Null,
        );
        for before in [
            exposing(running(), json!([]), Value::Null),
            exposing(
                running(),
                json!([at_private(8080, "tcp", false)]),
                json!("100.64.0.1"),
            ),
        ] {
            let corral = Fake::in_turn(vec![(200, before), (200, shared.clone())]);
            let people = http_to(Some(Audience::People(family())));
            let (outcome, calls) = ran(&Command::Expose(tcp(8080), people), &corral);
            assert_eq!(outcome.unwrap(), "https://adam.corral.example");
            assert_eq!(
                calls,
                [
                    "GET /api/sandbox".to_owned(),
                    format!(
                        r#"POST /api/sandbox/expose {{"audience":"people","insecure":false,"kind":"hostname","origin":"http","port":{{"number":8080,"protocol":"tcp"}},"share":{FAMILY}}}"#
                    ),
                ]
            );
        }
    }

    #[test]
    fn expose_says_why_corral_refuses_an_audience() {
        let exposed = exposing(
            running(),
            json!([at_hostname(8080, "adam.corral.example", "only-me", false)]),
            Value::Null,
        );
        let alice = Audience::People(Share {
            members: vec!["alice".to_owned()],
            ..Share::default()
        });
        for refusal in [
            "invalid: no member is called alice",
            "invalid: alice has no email address on their account",
        ] {
            let corral = Fake::in_turn(vec![
                (200, exposed.clone()),
                (400, json!({ "error": refusal })),
            ]);
            let expose = Command::Expose(tcp(8080), http_to(Some(alice.clone())));
            assert_eq!(ran(&expose, &corral).0, Err(refusal.to_owned()));
        }

        let unknown = Fake::answering(401, json!({"error": "not the token of a running sandbox"}));
        let anyone = Command::Expose(tcp(8080), http_to(Some(Audience::Anyone)));
        let (outcome, calls) = ran(&anyone, &unknown);
        assert_eq!(
            outcome,
            Err("not the token of a running sandbox".to_owned())
        );
        assert_eq!(calls, ["GET /api/sandbox"]);
    }

    #[test]
    fn an_audience_change_takes_no_https() {
        let exposed = exposing(
            running(),
            json!([at_hostname(8443, "adam.corral.example", "only-me", false)]),
            Value::Null,
        );
        for insecure in [false, true] {
            let how = ExposeHow::Hostname {
                origin: Origin::Https { insecure },
                audience: Some(Audience::Anyone),
            };
            let (outcome, calls) = ran(
                &Command::Expose(tcp(8443), how),
                &Fake::answering(200, exposed.clone()),
            );
            assert_eq!(
                outcome,
                Err(
                    "--https and --insecure set how a port is exposed; to change who may open \
                     an exposed port, give only --only-me, --anyone or --share"
                        .to_owned()
                ),
                "{insecure}"
            );
            assert_eq!(calls, ["GET /api/sandbox"]);
        }
    }

    #[test]
    fn status_shows_people_with_the_count() {
        let mut web = at_hostname(8080, "adam.corral.example", "people", false);
        web["share"] = serde_json::from_str(FAMILY).unwrap();
        let mut docs = at_hostname(8443, "docs-adam.corral.example", "people", false);
        docs["share"] = json!({"emails": [], "groups": [], "members": ["eve"]});
        let sandbox = exposing(running(), json!([web, docs]), Value::Null);
        let (outcome, _) = ran(&Command::Status, &Fake::answering(200, sandbox));
        assert_eq!(
            outcome.unwrap(),
            "Sandbox     main.adam\nState       running\nImage       ubuntu\nSize        small\n\
             Public      https://adam.corral.example, port 8080/tcp, People (3)\n\
             \x20           https://docs-adam.corral.example, port 8443/tcp, People (1)"
        );
    }

    #[test]
    fn status_and_reach_say_when_an_audience_change_is_still_being_applied() {
        let mut web = at_hostname(8080, "adam.corral.example", "anyone", false);
        web["audiencePending"] = json!(true);
        let mut docs = at_hostname(8443, "docs-adam.corral.example", "people", false);
        docs["share"] = serde_json::from_str(FAMILY).unwrap();
        docs["audiencePending"] = json!(true);
        let sandbox = exposing(running(), json!([web, docs]), Value::Null);
        let public = "\
Public      https://adam.corral.example, port 8080/tcp, Anyone (being updated)
            https://docs-adam.corral.example, port 8443/tcp, People (3) (being updated)";

        let (outcome, _) = ran(&Command::Status, &Fake::answering(200, sandbox.clone()));
        assert_eq!(
            outcome.unwrap(),
            format!(
                "Sandbox     main.adam\nState       running\nImage       ubuntu\n\
                 Size        small\n{public}"
            )
        );
        let (outcome, _) = ran(&Command::Reach, &Fake::answering(200, sandbox));
        assert_eq!(outcome.unwrap(), public);
    }

    #[test]
    fn expose_private_prints_the_address() {
        let dns = Port {
            number: 53,
            protocol: Protocol::Udp,
        };
        let expose = Command::Expose(dns, ExposeHow::Private);
        for (answer, said) in [
            (
                exposing(
                    running(),
                    json!([at_private(53, "udp", false)]),
                    json!("100.64.0.1"),
                ),
                "Private: 100.64.0.1:53/udp, through WARP",
            ),
            (
                exposing(running(), json!([at_private(53, "udp", true)]), Value::Null),
                "Private: 53/udp, through WARP (being set up)",
            ),
        ] {
            let (outcome, calls) = ran(&expose, &Fake::answering(200, answer));
            assert_eq!(outcome.unwrap(), said);
            assert_eq!(
                calls,
                [
                    r#"POST /api/sandbox/expose {"kind":"private","port":{"number":53,"protocol":"udp"}}"#
                ]
            );
        }
        let refused = Fake::answering(
            400,
            json!({"error": "invalid: this Corral does not expose sandboxes"}),
        );
        assert_eq!(
            ran(&expose, &refused).0,
            Err("invalid: this Corral does not expose sandboxes".to_owned())
        );
    }

    #[test]
    fn unexpose_names_the_port() {
        let answer = exposing(running(), json!([]), Value::Null);
        let (outcome, calls) = ran(&Command::Unexpose(tcp(8080)), &Fake::answering(200, answer));
        assert_eq!(outcome.unwrap(), "Unexposed 8080/tcp");
        assert_eq!(calls, ["DELETE /api/sandbox/expose/8080-tcp"]);

        let dns = Port {
            number: 53,
            protocol: Protocol::Udp,
        };
        let missing = Fake::answering(404, json!({"error": "not found: exposed port 53/udp"}));
        let (outcome, calls) = ran(&Command::Unexpose(dns), &missing);
        assert_eq!(outcome, Err("not found: exposed port 53/udp".to_owned()));
        assert_eq!(calls, ["DELETE /api/sandbox/expose/53-udp"]);
    }

    fn three_exposures(sandbox: Value) -> Value {
        exposing(
            sandbox,
            json!([
                at_private(5432, "tcp", false),
                at_hostname(8080, "adam.corral.example", "only-me", false),
                at_hostname(8443, "k3x9-adam.corral.example", "anyone", true),
            ]),
            json!("100.64.0.1"),
        )
    }

    const PUBLIC: &str = "\
Public      Private: 100.64.0.1:5432/tcp, through WARP
            https://adam.corral.example, port 8080/tcp, Only me
            https://k3x9-adam.corral.example, port 8443/tcp, Anyone (being set up)";

    #[test]
    fn status_lists_the_exposures() {
        let reached = reaching(&reach(
            &["8080/tcp"],
            &["8080/tcp"],
            Some("192.168.2.241"),
            false,
        ));
        let (outcome, _) = ran(
            &Command::Status,
            &Fake::answering(200, three_exposures(reached.clone())),
        );
        assert_eq!(
            outcome.unwrap(),
            format!(
                "Sandbox     main.adam\nState       running\nImage       ubuntu\n\
                 Size        small\nReach       192.168.2.241, ports 8080/tcp\n{PUBLIC}\n\
                 Deletes     at 2026-11-23T12:10:00Z, unless cancelled in the web UI"
            )
        );

        let none = exposing(reached, json!([]), Value::Null);
        let (outcome, _) = ran(&Command::Status, &Fake::answering(200, none));
        assert!(!outcome.unwrap().contains("Public"));
    }

    #[test]
    fn reach_lists_the_exposures_after_the_address() {
        let reached = reaching(&reach(
            &["8080/tcp"],
            &["8080/tcp"],
            Some("192.168.2.241"),
            false,
        ));
        for (sandbox, said) in [
            (
                three_exposures(reached),
                format!("Reach       192.168.2.241, ports 8080/tcp\n{PUBLIC}"),
            ),
            (three_exposures(reaching(&Value::Null)), PUBLIC.to_owned()),
            (
                exposing(reaching(&Value::Null), json!([]), Value::Null),
                "No reach".to_owned(),
            ),
        ] {
            let (outcome, _) = ran(&Command::Reach, &Fake::answering(200, sandbox));
            assert_eq!(outcome.unwrap(), said);
        }
    }

    #[test]
    fn status_ends_with_the_notices_of_the_last_start() {
        assert_eq!(
            with_notices("State running".to_owned(), &[]),
            "State running"
        );
        assert_eq!(
            with_notices(
                "State running".to_owned(),
                &["Corral could not write ~/x.".to_owned()]
            ),
            "State running\n\nAt the last start:\n  Corral could not write ~/x."
        );
    }

    #[test]
    fn delete_asks_for_the_name_before_calling_corral() {
        let (outcome, calls) = ran(&Command::Delete(None), &Fake::answering(202, Value::Null));
        let refused = outcome.unwrap_err();
        assert!(
            refused.ends_with("run: corral delete --confirm main"),
            "{refused}"
        );
        assert_eq!(calls, [] as [String; 0]);

        let scheduled = Fake::answering(202, json!({"deleteAt": "2026-11-23T12:10:00Z"}));
        let (outcome, calls) = ran(&Command::Delete(Some("main".to_owned())), &scheduled);
        assert_eq!(
            outcome.unwrap(),
            "main goes to sleep now and is deleted at 2026-11-23T12:10:00Z. Until then, cancel \
             the deletion on its page: https://corral.example.com/sandboxes/main"
        );
        assert_eq!(calls, [r#"POST /api/sandbox/delete {"confirm":"main"}"#]);
    }

    #[test]
    fn refusals_carry_corrals_explanation() {
        let off = Fake::answering(403, json!({"error": "deleting from inside is off"}));
        let (outcome, _) = ran(&Command::Delete(Some("main".to_owned())), &off);
        assert_eq!(outcome, Err("deleting from inside is off".to_owned()));
        let (outcome, _) = ran(&Command::Sleep, &Fake::answering(502, Value::Null));
        assert_eq!(outcome, Err("Corral answered 502".to_owned()));
    }
}
