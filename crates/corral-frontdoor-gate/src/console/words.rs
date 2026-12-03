//! How the console words what it shows, the same on a full screen and on lines.

use corral_api::dto::{CatalogDto, Choice, ExposedPort, ReachDto, SandboxDto};
use corral_api::setup_dto::{EntryDto, EntryKind};
use corral_core::domain::{SandboxName, SandboxStatus, Shared};

use super::setup::{Group, Held, Preset, SetupScreen, held};
use super::{Action, Console, Mode, SHOWN};
use crate::lobby::progress;

pub(crate) const TITLE: &str = " Corral: your sandboxes ";

pub(crate) const INTRO: &str = "Corral: your sandboxes. Type ? for help, or q to leave.";

pub(crate) const LOADING: &str = "Loading your sandboxes...";

pub(crate) const EMPTY: &str = "No sandbox yet. Press n to make one.";

pub(crate) const KEYS: &str = "Up/Down: move  Tab: setup  Esc or q: leave";

const ACTIONS: &str = "Enter: shell  w: wake  s: sleep  r: restart  *: default  x: delete  n: new";

const NEW: &str = "n: new";

pub(crate) const DELETE_KEYS: &str = "Enter: delete it  Esc: keep it";

pub(crate) const HELP: [&str; 4] = [
    "Type a sandbox's number to open a shell in it, or a letter and its number:",
    "  w 2  wake it    s 2  put it to sleep    r 2  restart it",
    "  * 2  make it the default    x 2  delete it    setup 2  its setup",
    "Type n to make a sandbox, Enter to list your sandboxes again, or q to leave.",
];

pub(crate) const PROMPT: &str = "> ";

pub(crate) const SESSION_ENDED: &str = "Your session ended. Open the console again.";

pub(crate) const TIMED_OUT: &str = "Corral did not answer in time.";

pub(crate) const STILL_WORKING: &str = "Still working...";

pub(crate) const DELETES: &str =
    "This deletes the sandbox and everything in its home directory. It cannot be undone.";

pub(crate) const SETUP_TITLE: &str = " Corral: your setup ";

pub(crate) const LOADING_SETUP: &str = "Loading your setup...";

pub(crate) const NO_ENTRY: &str = "No entry yet. Make one in the web UI, at the address below.";

pub(crate) const SETUP_KEYS: &str = "Up/Down: move  Tab: sandboxes  Esc or q: leave";

pub(crate) const SETUP_ACTIONS: &str = "Space: attach or detach  Enter: choose the sandbox";

pub(crate) const PICK_KEYS: &str = "Up/Down: move  Enter: choose  Esc: back";

pub(crate) const CHOOSE: &str = "Choose the sandbox to attach entries to:";

pub(crate) const SETUP_HELP: [&str; 3] = [
    "Type a letter and an entry's number:",
    "  a 3  attach it    t 3  detach it",
    "Type setup and a sandbox's number to show that one, Enter to list your sandboxes again, or q \
     to leave.",
];

pub(crate) const REQUIRED: &str = "Required by your admin";

pub(crate) const SHADOWED: &str = "Yours takes its place";

pub(crate) const SHADOWS: &str = "Yours, in place of the shared one";

pub(crate) const OVERRIDDEN: &str = "overridden here";

/// Where the member makes what the console only attaches and detaches.
pub(crate) fn web(base: &str) -> String {
    format!(
        "Make entries, presets and overrides in the web UI: {}/setup",
        base.trim_end_matches('/')
    )
}

/// The sandbox the Setup screen attaches entries to, or how to choose one: by its keys, or on
/// lines by what is typed.
pub(crate) fn setup_sandbox(console: &Console, setup: &SetupScreen, typed: bool) -> String {
    match (&setup.sandbox, console.sandboxes.is_empty(), typed) {
        (Some(name), _, _) => format!("Sandbox: {name}"),
        (None, true, false) => "No sandbox yet. Press Tab, then n to make one.".to_owned(),
        (None, true, true) => "No sandbox yet. Press Enter, then type n to make one.".to_owned(),
        (None, false, false) => "Press Enter to choose the sandbox.".to_owned(),
        (None, false, true) => {
            "Type setup and a sandbox's number to choose the sandbox.".to_owned()
        }
    }
}

/// The keys that act on the Setup screen.
pub(crate) fn setup_actions(console: &Console, setup: &SetupScreen) -> &'static str {
    if setup.picking.is_some() || console.sandboxes.is_empty() {
        ""
    } else {
        SETUP_ACTIONS
    }
}

pub(crate) fn heading(group: Group) -> String {
    match group {
        Group::Shared => "Shared".to_owned(),
        Group::Preset(preset) => format!("{} (preset)", preset_name(preset)),
        Group::Yours => "Yours".to_owned(),
    }
}

fn preset_name(preset: Preset) -> &'static str {
    match preset {
        Preset::Llm => "LLM providers",
        Preset::Git => "Git identity",
        Preset::Mcp => "MCP servers",
        Preset::Dotfiles => "Dotfiles",
    }
}

/// A variable's name, or a file's path in the home.
pub(crate) fn entry(entry: &EntryDto) -> String {
    let fields = &entry.entry;
    match fields.kind {
        EntryKind::Variable => fields.target.clone(),
        EntryKind::File => format!("~/{}", fields.target),
    }
}

/// What an entry is, in place of its value: a secret says so, a variable that it is set.
fn what(entry: &EntryDto) -> String {
    let fields = &entry.entry;
    let mut words = vec![match fields.kind {
        EntryKind::Variable => "variable",
        EntryKind::File => "file",
    }];
    if fields.template {
        words.push("template");
    }
    if fields.executable {
        words.push("executable");
    }
    if fields.secret {
        words.push("secret");
    } else if fields.kind == EntryKind::Variable {
        words.push("set");
    }
    words.join(", ")
}

/// An entry's row on the sandbox shown: its mark, its name or path, what it is, and what else
/// there is to know of it.
pub(crate) fn entry_cells(entry: &EntryDto, sandbox: Option<&SandboxName>) -> [String; 4] {
    let held = sandbox.map(|sandbox| held(entry, sandbox));
    let mark = match held {
        None => "",
        Some(Held::Required) => "=",
        Some(Held::Attached { .. }) => "[x]",
        Some(Held::Detached) => "[ ]",
    };
    let mut notes = Vec::new();
    if entry.shared == Some(Shared::Required) {
        notes.push(REQUIRED);
    }
    if entry.shadowed {
        notes.push(SHADOWED);
    }
    if entry.shadows {
        notes.push(SHADOWS);
    }
    if held == Some(Held::Attached { overridden: true }) {
        notes.push(OVERRIDDEN);
    }
    [
        mark.to_owned(),
        self::entry(entry),
        what(entry),
        notes.join("; "),
    ]
}

/// The widths of the names and of what they are, the widest of each.
pub(crate) fn entry_widths(rows: &[[String; 4]]) -> [usize; 2] {
    let widest = |column: usize| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .max()
            .unwrap_or(0)
    };
    [widest(1), widest(2)]
}

/// An entry's row, its notes left out: its mark first, when a sandbox is shown.
pub(crate) fn entry_row([mark, name, what, _]: &[String; 4], [names, whats]: [usize; 2]) -> String {
    let row = format!("{name:<names$}  {what:<whats$}");
    if mark.is_empty() {
        row
    } else {
        format!("{mark:<3} {row}")
    }
}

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
        Action::Attach(on) => format!("Attaching {} to {name}", on.entry),
        Action::Detach(on) => format!("Detaching {} from {name}", on.entry),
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
        Action::Attach(on) => format!("{} is attached to {name}.", on.entry),
        Action::Detach(on) => format!("{} is detached from {name}.", on.entry),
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

/// What went wrong with the last load, said differently once the screen's list is shown.
pub(crate) fn problem(console: &Console) -> Option<String> {
    let reason = console.problem.as_ref()?;
    let (shown, what) = match &console.mode {
        Mode::Setup(setup) => (setup.entries.is_some(), "setup"),
        _ => (console.refreshed.is_some(), "sandboxes"),
    };
    Some(if shown {
        format!("Could not refresh: {reason}. This is the last state Corral reported.")
    } else {
        format!("Loading your {what} failed: {reason}")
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
