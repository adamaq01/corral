//! The console on lines: the sandboxes as numbered rows under their headings, and on `?` what
//! can be typed.

use std::fmt::Write as _;

use corral_core::domain::SandboxStatus;

use super::{Console, words};
use crate::lobby::Shown;

pub(crate) fn intro() -> String {
    format!("{}\r\n", words::INTRO)
}

/// The sandboxes, or what can be typed, then the prompt; only what is happening while the first
/// load runs.
pub(crate) fn shown(console: &Console) -> Shown {
    let mut out = String::new();
    if console.help {
        let _ = write!(out, "{}\r\n", words::HELP);
    } else {
        if let Some(problem) = words::problem(console) {
            let _ = write!(out, "{problem}\r\n");
        }
        match console.refreshed {
            None if console.problem.is_none() => {
                return Shown::Asking(format!("{}\r\n", words::LOADING));
            }
            None => {}
            Some(_) if console.sandboxes.is_empty() => {
                let _ = write!(out, "{}\r\n", words::EMPTY);
            }
            Some(_) => rows(&mut out, console),
        }
    }
    out.push_str(words::PROMPT);
    Shown::Asking(out)
}

/// The sandboxes numbered from 1 under their headings, a failed one with why under it.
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::console::tests::{listing, loaded, sandbox, three};
    use crate::console::{Console, Effect, Event};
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
        let mut console = Console::new();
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

        let help = "?\r\nPress Enter to list your sandboxes again, or type q to leave.\r\n> ";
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
        let mut console = Console::new();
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
}
