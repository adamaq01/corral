use crate::first_start::Part;

pub const USAGE: &str = "\
corral acts on the Corral sandbox it runs in.

Usage:
  corral status                   Show this sandbox and its state
  corral reach                    Show this sandbox's address on the home network and its ports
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

#[cfg(test)]
mod tests {
    use super::{Command, parse};
    use crate::first_start::Part;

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
