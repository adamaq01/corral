//! The console on lines: the sandboxes, or the entries of the setup, as numbered rows under their
//! headings, what the last action did above them and a refusal under its row, on `?` what can be
//! typed, and the questions of a deletion or of the installer while one runs.

use std::fmt::Write as _;

use corral_api::setup_dto::EntryDto;
use corral_core::domain::SandboxStatus;

use super::setup::{SetupScreen, group};
use super::{Action, Console, Deletion, Mode, words};
use crate::lobby::{Program, Shown};

pub(crate) fn intro() -> String {
    format!("{}\r\n", words::INTRO)
}

/// The installer's question while it runs, the name before a deletion, the seconds of an action
/// under way, or else the sandboxes or the entries, or what can be typed, then the prompt; only
/// what is happening while the screen's first load runs.
pub(crate) fn shown(console: &Console) -> Shown {
    let setup = match &console.mode {
        Mode::Creating(installer) => return installer.shown(),
        Mode::Deleting(deletion) => return Shown::Asking(deleting(deletion)),
        Mode::Setup(setup) => Some(setup),
        Mode::List => None,
    };
    if let Some((doing, seconds)) = words::underway(console) {
        return Shown::Working { doing, seconds };
    }
    let mut out = String::new();
    if console.help {
        let help: &[&str] = match setup {
            Some(_) => &words::SETUP_HELP,
            None => &words::HELP,
        };
        for line in help {
            let _ = write!(out, "{line}\r\n");
        }
    } else {
        if let Some((said, _)) = &console.status {
            let _ = write!(out, "{said}\r\n");
        }
        if let Some(problem) = words::problem(console) {
            let _ = write!(out, "{problem}\r\n");
        }
        let loading = match setup {
            Some(setup) => setup.entries.is_none().then_some(words::LOADING_SETUP),
            None => console.refreshed.is_none().then_some(words::LOADING),
        };
        match (loading, setup) {
            (Some(loading), _) if console.problem.is_none() => {
                return Shown::Asking(format!("{loading}\r\n"));
            }
            (Some(_), _) => {}
            (None, Some(setup)) => entries(&mut out, console, setup),
            (None, None) if console.sandboxes.is_empty() => {
                let _ = write!(out, "{}\r\n", words::EMPTY);
            }
            (None, None) => rows(&mut out, console),
        }
    }
    out.push_str(words::PROMPT);
    Shown::Asking(out)
}

/// The sandbox the entries are attached to, the entries numbered from 1 under their groups, the
/// one an attachment was refused on with the refusal, and where the rest is made.
fn entries(out: &mut String, console: &Console, setup: &SetupScreen) {
    let _ = write!(out, "{}\r\n", words::setup_sandbox(console, setup, true));
    let entries: &[EntryDto] = setup.entries.as_deref().unwrap_or_default();
    if entries.is_empty() {
        let _ = write!(out, "{}\r\n", words::NO_ENTRY);
    }
    let rows: Vec<[String; 4]> = entries
        .iter()
        .map(|entry| words::entry_cells(entry, setup.sandbox.as_ref()))
        .collect();
    let widths = words::entry_widths(&rows);
    let mut heading = None;
    for (n, (entry, cells)) in entries.iter().zip(&rows).enumerate() {
        let of = group(entry);
        if heading != Some(of) {
            let _ = write!(out, "     {}\r\n", words::heading(of));
            heading = Some(of);
        }
        let row = format!("{}  {}", words::entry_row(cells, widths), cells[3]);
        let _ = write!(out, "{:>3}) {}\r\n", n + 1, row.trim_end());
        if let Some((Action::Attach(on) | Action::Detach(on), reason)) = &console.refusal
            && on.id == entry.entry.id
        {
            let _ = write!(out, "     {reason}\r\n");
        }
    }
    let _ = write!(out, "{}\r\n", words::web(&console.web));
}

/// The sandboxes numbered from 1 under their headings, a failed one with why under it, and the
/// one an action was refused on with the refusal.
fn rows(out: &mut String, console: &Console) {
    let rows: Vec<[String; 5]> = console.sandboxes.iter().map(words::cells).collect();
    let widths = words::widths(&rows);
    let headings = words::HEADINGS.map(str::to_owned);
    let _ = write!(out, "     {}\r\n", padded(&headings, &widths));
    for (n, (row, sandbox)) in rows.iter().zip(&console.sandboxes).enumerate() {
        let _ = write!(out, "{:>3}) {}\r\n", n + 1, padded(row, &widths));
        if let SandboxStatus::Failed(why) = &sandbox.status {
            let _ = write!(out, "     {}\r\n", words::failed(why));
        }
        if let Some((refused, reason)) = &console.refusal
            && *refused.sandbox() == sandbox.name
        {
            let _ = write!(out, "     {reason}\r\n");
        }
    }
}

fn padded(row: &[String; 5], widths: &[usize; 5]) -> String {
    let cells: Vec<String> = row
        .iter()
        .zip(widths)
        .map(|(cell, &width)| format!("{cell:<width$}"))
        .collect();
    cells.join("  ").trim_end().to_owned()
}

/// The name asked for before the sandbox is deleted, after the rule's problem when the one typed
/// is not its name.
fn deleting(deletion: &Deletion) -> String {
    let name = &deletion.name;
    let mut out = String::new();
    if deletion.wrong {
        let _ = write!(out, "Problem: {}\r\n", words::not_it(name));
    }
    let _ = write!(
        out,
        "{} {}\r\n{}, or press Enter to keep it: ",
        words::delete(name),
        words::DELETES,
        words::rule(name)
    );
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use corral_core::fakes::sandbox_name;

    use crate::console::tests::{
        REFUSED, WEB, act, entries, entry_id, listing, loaded, loaded_setup, sandbox, three,
    };
    use crate::console::{Action, Attachment, Console, Effect, Event};
    use crate::lobby::{Lines, View};

    const ROWS: &str = "     Name     State     Default  Reach address  Public\r\n  1) main     \
                        running   yes      192.168.1.40   2\r\n  2) work     sleeping           \
                        pending        0\r\n  3) scratch  failed                            0\r\n     \
                        Failed: ran out of memory\r\n> ";

    /// Types `text` into the view, applies what it makes, and returns what the terminal shows.
    fn typed(
        lines: &mut Lines<Console>,
        console: &mut Console,
        text: &str,
    ) -> (String, Vec<Effect>) {
        let mut out = String::new();
        let mut effects = Vec::new();
        for event in lines.input(text.as_bytes(), &mut out) {
            effects.extend(console.handle(event));
        }
        out.push_str(&lines.show(console));
        (out, effects)
    }

    #[test]
    fn the_sandboxes_are_numbered_under_their_headings_and_each_answer_is_asked_again() {
        let mut console = Console::new("adam", WEB);
        let mut lines = Lines::new();
        assert_eq!(
            lines.open(&console),
            "Corral: your sandboxes. Type ? for help, or q to leave.\r\nLoading your \
             sandboxes...\r\n"
        );
        assert_eq!(console.handle(Event::Seconds(0)), Some(Effect::Load));
        console.handle(loaded(three()));
        assert_eq!(lines.show(&console), ROWS);
        console.handle(Event::Seconds(1));
        assert_eq!(lines.show(&console), "");

        let help = "?\r\nType a sandbox's number to open a shell in it, or a letter and its \
                    number:\r\n  w 2  wake it    s 2  put it to sleep    r 2  restart it\r\n  * 2  \
                    make it the default    x 2  delete it    setup 2  its setup\r\nType n to make \
                    a sandbox, Enter to list your sandboxes again, or q to leave.\r\n> ";
        assert_eq!(
            typed(&mut lines, &mut console, "?\r"),
            (help.to_owned(), vec![])
        );
        assert_eq!(
            typed(&mut lines, &mut console, "?\r"),
            (help.to_owned(), vec![])
        );
        let listed = format!("\r\n{ROWS}");
        assert_eq!(
            typed(&mut lines, &mut console, "\r"),
            (listed.clone(), vec![])
        );
        assert_eq!(typed(&mut lines, &mut console, "\r"), (listed, vec![]));
        let (_, effects) = typed(&mut lines, &mut console, "q\r");
        assert_eq!(effects, [Effect::Leave]);
    }

    #[test]
    fn a_refresh_that_changes_the_list_shows_it_on_a_new_line_with_what_was_typed() {
        let mut console = listing(three());
        let mut lines = Lines::new();
        lines.open(&console);
        let (echo, _) = typed(&mut lines, &mut console, "w");
        assert_eq!(echo, "w");
        console.handle(loaded(three()));
        assert_eq!(lines.show(&console), "");
        let mut woken = three();
        woken[1] = sandbox("work", json!({ "size": "large" }));
        console.handle(loaded(woken));
        let shown = lines.show(&console);
        assert!(shown.starts_with("\r\n     Name"), "{shown:?}");
        assert!(
            shown.contains("\r\n  2) work     running                          0\r\n"),
            "{shown:?}"
        );
        assert!(shown.ends_with("\r\n> w"), "{shown:?}");
    }

    #[test]
    fn with_no_sandbox_or_a_failed_load_the_lines_say_so() {
        let console = listing(Vec::new());
        let mut lines = Lines::new();
        assert!(
            lines
                .open(&console)
                .ends_with("\r\nNo sandbox yet. Press n to make one.\r\n> "),
        );
        let mut console = Console::new("adam", WEB);
        let mut lines = Lines::new();
        lines.open(&console);
        console.handle(Event::Seconds(0));
        console.handle(Event::Loaded(Err("not signed in".to_owned())));
        assert_eq!(
            lines.show(&console),
            "Loading your sandboxes failed: not signed in\r\n> "
        );
        let mut console = listing(three());
        console.handle(Event::Seconds(6));
        console.handle(Event::Loaded(Err("not signed in".to_owned())));
        let mut lines = Lines::new();
        let shown = lines.show(&console);
        assert!(
            shown.starts_with(
                "Could not refresh: not signed in. This is the last state Corral reported.\r\n     \
                 Name"
            ),
            "{shown:?}"
        );
    }

    #[test]
    fn a_letter_and_a_number_act_on_that_sandbox_and_say_what_they_did() {
        let mut console = listing(three());
        let mut lines = Lines::new();
        lines.open(&console);
        let cases = [
            ("w 2", act("work", Action::Wake)),
            ("s 1", act("main", Action::Sleep)),
            ("r 3", act("scratch", Action::Restart)),
            ("* 2", act("work", Action::MakeDefault)),
            ("2", act("work", Action::Enter)),
            ("enter 1", act("main", Action::Enter)),
        ];
        for (answer, effect) in cases {
            let (_, effects) = typed(&mut lines, &mut console, &format!("{answer}\r"));
            assert_eq!(effects, [effect], "{answer}");
            console.handle(Event::Acted(Err(REFUSED.to_owned())));
        }
        for wrong in ["s 9", "s", "w two", "z 1"] {
            let (out, effects) = typed(&mut lines, &mut console, &format!("{wrong}\r"));
            assert_eq!(effects, [], "{wrong}");
            assert!(out.contains("Type a sandbox's number"), "{wrong}: {out:?}");
        }

        typed(&mut lines, &mut console, "w 2\r");
        console.handle(Event::Acted(Ok(())));
        let shown = lines.show(&console);
        assert!(
            shown.starts_with("\r\nwork is waking.\r\n     Name"),
            "{shown:?}"
        );
        typed(&mut lines, &mut console, "s 2\r");
        console.handle(Event::Acted(Err(REFUSED.to_owned())));
        let shown = lines.show(&console);
        assert!(
            shown.contains(
                "  2) work     sleeping           pending        0\r\n     conflict: a session \
                 holds work awake\r\n  3) scratch"
            ),
            "{shown:?}"
        );
        assert!(!shown.contains("work is waking."), "{shown:?}");
    }

    #[test]
    fn an_action_under_way_counts_its_seconds_then_the_list_comes_back() {
        let mut console = listing(three());
        let mut lines = Lines::new();
        lines.open(&console);
        let (out, effects) = typed(&mut lines, &mut console, "2\r");
        assert_eq!(effects, [act("work", Action::Enter)]);
        assert_eq!(out, "2\r\nWaking work... 0 s");
        console.handle(Event::Seconds(13));
        assert_eq!(lines.show(&console), "\rWaking work... 12 s");
        let (out, effects) = typed(&mut lines, &mut console, "w 1\r");
        assert_eq!(effects, []);
        assert_eq!(out, "w 1\r\nWaking work... 12 s");
        let refused = "cannot wake sandbox work: one sandbox runs at a time";
        console.handle(Event::Acted(Err(refused.to_owned())));
        let shown = lines.show(&console);
        assert!(shown.starts_with("\r\n     Name"), "{shown:?}");
        assert!(
            shown.contains(&format!(
                "  2) work     sleeping           pending        0\r\n     {refused}\r\n"
            )),
            "{shown:?}"
        );
    }

    #[test]
    fn x_and_a_number_ask_for_the_name_and_enter_alone_keeps_the_sandbox() {
        let mut console = listing(three());
        let mut lines = Lines::new();
        lines.open(&console);
        let ask = "Delete scratch? This deletes the sandbox and everything in its home directory. \
                   It cannot be undone.\r\nType scratch to delete it, or press Enter to keep it: ";
        assert_eq!(
            typed(&mut lines, &mut console, "x 3\r"),
            (format!("x 3\r\n{ask}"), vec![])
        );
        assert_eq!(
            typed(&mut lines, &mut console, "main\r"),
            (
                format!("main\r\nProblem: that is not scratch\r\n{ask}"),
                vec![]
            )
        );
        let (out, effects) = typed(&mut lines, &mut console, "\r");
        assert_eq!(effects, []);
        assert!(out.starts_with("\r\n     Name"), "{out:?}");
        typed(&mut lines, &mut console, "x 3\r");
        let (_, effects) = typed(&mut lines, &mut console, "scratch\r");
        assert_eq!(effects, [act("scratch", Action::Delete)]);
    }

    #[test]
    fn n_asks_the_installers_own_questions_then_comes_back_to_the_list() {
        let mut console = listing(three());
        let mut lines = Lines::new();
        lines.open(&console);
        let (out, _) = typed(&mut lines, &mut console, "n\r");
        assert_eq!(out, "n\r\nName the sandbox (a-z, 0-9 and -, up to 32): ");
        let mut out = String::new();
        for answer in ["fresh", "", "2", "", ""] {
            out = typed(&mut lines, &mut console, &format!("{answer}\r")).0;
        }
        assert!(out.contains("Size         Large (large)\r\n"), "{out:?}");
        assert!(out.ends_with("Create it? [Y/n]: "), "{out:?}");
        let (out, effects) = typed(&mut lines, &mut console, "\r");
        assert!(
            matches!(effects.as_slice(), [Effect::Act(Action::Create(_))]),
            "{effects:?}"
        );
        assert_eq!(out, "\r\nCreating fresh.adam... 0 s");
        console.handle(Event::Acted(Ok(())));
        let shown = lines.show(&console);
        assert!(
            shown.starts_with("\r\nfresh is made.\r\n     Name"),
            "{shown:?}"
        );
    }

    const ON_MAIN: &str = "Sandbox: main\r\n     Shared\r\n  1) =   GATEWAY_URL          variable, \
                           set     Required by your admin\r\n  2) [ ] OPENAI_BASE_URL      variable, \
                           set     Yours takes its place\r\n     LLM providers (preset)\r\n  3) [x] \
                           ANTHROPIC_API_KEY    variable, secret\r\n  4) [x] OPENAI_BASE_URL      \
                           variable, set     Yours, in place of the shared one; overridden here\r\n     \
                           Git identity (preset)\r\n  5) [x] ~/.git-credentials   file, secret\r\n  6) \
                           [ ] ~/.gitconfig         file\r\n     Yours\r\n  7) [x] ~/.config/tool.toml  \
                           file, template\r\n  8) [ ] EDITOR               variable, set\r\nMake \
                           entries, presets and overrides in the web UI: \
                           https://corral.example.com/setup\r\n> ";

    const SETUP_HELP: &str = "Type a letter and an entry's number:\r\n  a 3  attach it    t 3  \
                              detach it\r\nType setup and a sandbox's number to show that one, Enter \
                              to list your sandboxes again, or q to leave.\r\n> ";

    fn on(n: u8, entry: &str, sandbox: &str) -> Attachment {
        Attachment {
            sandbox: sandbox_name(sandbox),
            id: entry_id(n),
            entry: entry.to_owned(),
        }
    }

    #[test]
    fn setup_numbers_the_entries_under_their_groups_and_enter_lists_the_sandboxes_again() {
        let mut console = listing(three());
        let mut lines = Lines::new();
        lines.open(&console);
        let (out, effects) = typed(&mut lines, &mut console, "setup\r");
        assert_eq!(effects, [Effect::LoadSetup]);
        assert_eq!(out, "setup\r\nLoading your setup...\r\n");
        console.handle(loaded_setup(three(), entries()));
        assert_eq!(lines.show(&console), ON_MAIN);
        let help = format!("?\r\n{SETUP_HELP}");
        assert_eq!(typed(&mut lines, &mut console, "?\r"), (help, vec![]));
        assert_eq!(
            typed(&mut lines, &mut console, "setup\r"),
            (format!("setup\r\n{ON_MAIN}"), vec![])
        );
        let (out, effects) = typed(&mut lines, &mut console, "\r");
        assert_eq!(effects, []);
        assert!(out.starts_with("\r\n     Name     State"), "{out:?}");
        assert!(out.ends_with("Failed: ran out of memory\r\n> "), "{out:?}");
    }

    #[test]
    fn a_or_t_and_an_entrys_number_attach_or_detach_it_on_the_sandbox_setup_names() {
        let mut console = listing(three());
        let mut lines = Lines::new();
        lines.open(&console);
        let (_, effects) = typed(&mut lines, &mut console, "setup 2\r");
        assert_eq!(effects, [Effect::LoadSetup]);
        console.handle(loaded_setup(three(), entries()));
        let shown = lines.show(&console);
        assert!(shown.starts_with("Sandbox: work\r\n"), "{shown:?}");
        assert!(
            shown.contains(
                "  2) [x] OPENAI_BASE_URL      variable, set     Yours takes its place\r\n"
            ),
            "{shown:?}"
        );
        let cases = [
            ("a 6", Action::Attach(on(5, "~/.gitconfig", "work"))),
            ("t 3", Action::Detach(on(6, "ANTHROPIC_API_KEY", "work"))),
            ("a 4", Action::Attach(on(8, "OPENAI_BASE_URL", "work"))),
        ];
        for (answer, action) in cases {
            let (_, effects) = typed(&mut lines, &mut console, &format!("{answer}\r"));
            assert_eq!(effects, [Effect::Act(action)], "{answer}");
            console.handle(Event::Acted(Ok(())));
        }
        assert!(
            lines
                .show(&console)
                .starts_with("\r\nOPENAI_BASE_URL is attached to work.\r\nSandbox: work"),
        );
        for required in ["t 1", "a 1"] {
            let (out, effects) = typed(&mut lines, &mut console, &format!("{required}\r"));
            assert_eq!(effects, [], "{required}");
            assert!(!out.contains("Type a letter"), "{required}: {out:?}");
        }
        for wrong in ["a 9", "a", "x 2", "t two", "setup 9", "2"] {
            let (out, effects) = typed(&mut lines, &mut console, &format!("{wrong}\r"));
            assert_eq!(effects, [], "{wrong}");
            assert!(
                out.contains("Type a letter and an entry's number:"),
                "{wrong}: {out:?}"
            );
        }

        let (out, _) = typed(&mut lines, &mut console, "setup 1\r");
        assert!(out.contains("Sandbox: main\r\n"), "{out:?}");
        typed(&mut lines, &mut console, "a 6\r");
        console.handle(Event::Acted(Err(REFUSED.to_owned())));
        let shown = lines.show(&console);
        assert!(
            shown.contains(&format!(
                "  6) [ ] ~/.gitconfig         file\r\n     {REFUSED}\r\n     Yours\r\n"
            )),
            "{shown:?}"
        );
    }
}
