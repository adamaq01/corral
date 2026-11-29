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
use crate::command::{Command, USAGE};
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
            Ok(reach(&reply)
                .map_or_else(|| "No reach".to_owned(), |reach| labelled("Reach", &reach)))
        }
        Command::Help | Command::FirstStart(_) | Command::AgentsApply | Command::Connector => {
            Ok(USAGE.to_owned())
        }
    }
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
    if let Some(reach) = reach(sandbox) {
        lines.push(labelled("Reach", &reach));
    }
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
    let listed = |ports: &Value| -> Vec<String> {
        let ports = ports.as_array().into_iter().flatten();
        ports
            .map(|port| {
                format!(
                    "{}/{}",
                    port["number"],
                    port["protocol"].as_str().unwrap_or("?")
                )
            })
            .collect()
    };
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use serde_json::{Value, json};

    use super::{run, with_notices};
    use crate::client::{Corral, Reply};
    use crate::command::Command;
    use crate::sandbox_file::{Repository, SandboxFile};

    /// Answers every call with one reply and records the calls.
    struct Fake {
        status: u16,
        body: Value,
        calls: RefCell<Vec<String>>,
    }

    impl Fake {
        fn answering(status: u16, body: Value) -> Self {
            Self {
                status,
                body,
                calls: RefCell::default(),
            }
        }

        fn reply(&self, call: String) -> Reply {
            self.calls.borrow_mut().push(call);
            Reply {
                status: self.status,
                body: self.body.clone(),
            }
        }
    }

    impl Corral for Fake {
        fn get(&self, path: &str) -> Result<Reply, String> {
            Ok(self.reply(format!("GET {path}")))
        }

        fn post(&self, path: &str, body: &Value) -> Result<Reply, String> {
            Ok(self.reply(format!("POST {path} {body}")))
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
