//! How the console words what it shows, the same on a full screen and on lines.

use corral_api::dto::{CatalogDto, Choice, ExposedPort, ReachDto, SandboxDto};
use corral_core::domain::{SandboxName, SandboxStatus};

use super::{Action, Console, Mode, SHOWN};
use crate::lobby::progress;

pub(crate) const TITLE: &str = " Corral: your sandboxes ";

pub(crate) const INTRO: &str = "Corral: your sandboxes. Type ? for help, or q to leave.";

pub(crate) const LOADING: &str = "Loading your sandboxes...";

pub(crate) const EMPTY: &str = "No sandbox yet. Press n to make one.";

pub(crate) const KEYS: &str = "Up/Down: move  Esc or q: leave";

const ACTIONS: &str = "Enter: shell  w: wake  s: sleep  r: restart  *: default  x: delete  n: new";

const NEW: &str = "n: new";

pub(crate) const DELETE_KEYS: &str = "Enter: delete it  Esc: keep it";

pub(crate) const HELP: [&str; 4] = [
    "Type a sandbox's number to open a shell in it, or a letter and its number:",
    "  w 2  wake it    s 2  put it to sleep    r 2  restart it",
    "  * 2  make it the default    x 2  delete it",
    "Type n to make a sandbox, Enter to list your sandboxes again, or q to leave.",
];

pub(crate) const PROMPT: &str = "> ";

pub(crate) const SESSION_ENDED: &str = "Your session ended. Open the console again.";

pub(crate) const STILL_WORKING: &str = "Still working...";

pub(crate) const DELETES: &str =
    "This deletes the sandbox and everything in its home directory. It cannot be undone.";

/// The keys that act, where the console is.
pub(crate) fn actions(console: &Console) -> &'static str {
    match (&console.mode, console.selection(), &console.catalog) {
        (Mode::Deleting(_), _, _) | (_, None, None) => "",
        (_, None, Some(_)) => NEW,
        (_, Some(_), _) => ACTIONS,
    }
}

/// What an action is doing while it runs, such as "Waking main".
pub(crate) fn doing(action: &Action) -> String {
    let name = action.sandbox();
    match action {
        Action::Enter(_) | Action::Wake(_) => format!("Waking {name}"),
        Action::Sleep(_) => format!("Putting {name} to sleep"),
        Action::Restart(_) => format!("Restarting {name}"),
        Action::MakeDefault(_) => format!("Making {name} the default"),
        Action::Delete(_) => format!("Deleting {name}"),
        Action::Create(_) => format!("Creating {name}"),
    }
}

/// What an action did, once the API took it.
pub(crate) fn done(action: &Action) -> String {
    let name = action.sandbox();
    match action {
        Action::Enter(_) | Action::Wake(_) => format!("{name} is waking."),
        Action::Sleep(_) => format!("{name} is going to sleep."),
        Action::Restart(_) => format!("{name} is restarting."),
        Action::MakeDefault(_) => format!("{name} is now the default."),
        Action::Delete(_) => format!("{name} is being deleted."),
        Action::Create(_) => format!("{name} is made."),
    }
}

/// The action under way, as what it does and for how many seconds.
pub(crate) fn underway(console: &Console) -> Option<(String, u64)> {
    let pending = console.pending.as_ref()?;
    Some((
        doing(&pending.action),
        console.now.saturating_sub(pending.since),
    ))
}

/// The status line: what the last action did, for five seconds, or else how long the one under
/// way has lasted, from its first second.
pub(crate) fn status(console: &Console) -> Option<String> {
    let said = console.status.as_ref();
    match said.filter(|&&(_, at)| console.now < at + SHOWN) {
        Some((said, _)) => Some(said.clone()),
        None => underway(console)
            .filter(|&(_, seconds)| seconds > 0)
            .map(|(doing, seconds)| progress(&doing, seconds)),
    }
}

pub(crate) fn delete(name: &SandboxName) -> String {
    format!("Delete {name}?")
}

/// The rule a deletion's prompt says before the API is asked.
pub(crate) fn rule(name: &SandboxName) -> String {
    format!("Type {name} to delete it")
}

pub(crate) fn not_it(name: &SandboxName) -> String {
    format!("that is not {name}")
}

pub(crate) const HEADINGS: [&str; 5] = ["Name", "State", "Default", "Reach address", "Public"];

pub(crate) fn state(status: &SandboxStatus) -> &'static str {
    match status {
        SandboxStatus::Starting => "starting",
        SandboxStatus::Running => "running",
        SandboxStatus::Sleeping => "sleeping",
        SandboxStatus::Failed(_) => "failed",
        SandboxStatus::Deleting => "deleting",
    }
}

/// A sandbox's row, under `HEADINGS`.
pub(crate) fn cells(sandbox: &SandboxDto) -> [String; 5] {
    let reach = sandbox
        .reach
        .as_ref()
        .and_then(|reach| match &reach.address {
            Some(address) => Some(address.clone()),
            None => reach.pending.then(|| "pending".to_owned()),
        });
    [
        sandbox.name.to_string(),
        state(&sandbox.status).to_owned(),
        if sandbox.is_default { "yes" } else { "" }.to_owned(),
        reach.unwrap_or_default(),
        sandbox.exposures.ports.len().to_string(),
    ]
}

/// Each column's width: its widest cell, or its heading.
pub(crate) fn widths(rows: &[[String; 5]]) -> [usize; 5] {
    std::array::from_fn(|column| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .fold(HEADINGS[column].len(), usize::max)
    })
}

/// Why a failed sandbox failed.
pub(crate) fn failed(why: &str) -> String {
    format!("Failed: {why}")
}

/// What went wrong with the last load, said differently once a list is shown.
pub(crate) fn problem(console: &Console) -> Option<String> {
    let reason = console.problem.as_ref()?;
    Some(match console.refreshed {
        Some(_) => format!("Could not refresh: {reason}. This is the last state Corral reported."),
        None => format!("Loading your sandboxes failed: {reason}"),
    })
}

pub(crate) fn updated(seconds: u64) -> String {
    format!("updated {seconds} s ago")
}

/// The selected sandbox's detail, as labelled lines; a label repeats as empty.
pub(crate) fn detail(
    sandbox: &SandboxDto,
    catalog: Option<&CatalogDto>,
) -> Vec<(&'static str, String)> {
    let mut lines = Vec::new();
    if let SandboxStatus::Failed(why) = &sandbox.status {
        lines.push(("Failed", why.clone()));
    }
    lines.extend([
        (
            "Image",
            choice(
                catalog.map(|catalog| catalog.images.as_slice()),
                &sandbox.image,
            ),
        ),
        (
            "Size",
            choice(
                catalog.map(|catalog| catalog.sizes.as_slice()),
                sandbox.size.as_str(),
            ),
        ),
        ("SSH", ssh(sandbox)),
        (
            "Reach",
            sandbox
                .reach
                .as_ref()
                .map_or_else(|| "none".to_owned(), reach),
        ),
    ]);
    let exposures = &sandbox.exposures;
    if exposures.ports.is_empty() {
        lines.push(("Public", "none".to_owned()));
    }
    for (n, port) in exposures.ports.iter().enumerate() {
        let label = if n == 0 { "Public" } else { "" };
        lines.push((label, exposed(port, exposures.private_address.as_deref())));
    }
    lines
}

/// A catalog choice by its label and key, or the key alone when the catalog no longer has it.
fn choice(choices: Option<&[Choice]>, key: &str) -> String {
    match choices
        .into_iter()
        .flatten()
        .find(|choice| choice.key == key)
    {
        Some(choice) => format!("{} ({key})", choice.label),
        None => key.to_owned(),
    }
}

fn ssh(sandbox: &SandboxDto) -> String {
    let ssh = &sandbox.ssh;
    format!(
        "ssh -p {} {}@{}",
        ssh.endpoint.port, ssh.username, ssh.endpoint.host
    )
}

/// The address and the ports in force, or those asked for until a start applies them.
fn reach(reach: &ReachDto) -> String {
    let ports = match (&reach.ports, &reach.requested) {
        (ports, Some(requested)) if ports.is_empty() => requested,
        (ports, _) => ports,
    };
    let ports: Vec<String> = ports.iter().map(ToString::to_string).collect();
    let address = match &reach.address {
        Some(address) => address.as_str(),
        None if reach.pending => "address pending",
        None => "no address",
    };
    format!("{address} on {}", ports.join(", "))
}

fn exposed(exposed: &ExposedPort, private_address: Option<&str>) -> String {
    let at = match (&exposed.hostname, private_address) {
        (Some(hostname), _) => format!("https://{hostname}"),
        (None, Some(address)) => format!("{address}:{}", exposed.port.number()),
        (None, None) => "private address pending".to_owned(),
    };
    let mut line = format!("{}  {at}", exposed.port);
    if exposed.removing {
        line.push_str(", being removed");
    } else if exposed.pending {
        line.push_str(", being set up");
    }
    line
}
