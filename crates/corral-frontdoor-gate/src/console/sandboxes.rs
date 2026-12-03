//! The Sandboxes screen: the member's sandboxes in a table, with the selected one's detail under
//! it, or beside it on a wide terminal, and the keys that act on them.

use corral_core::domain::SandboxStatus;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Padding, Paragraph, Row, Table, TableState, Wrap};

use super::{Console, Deletion, Mode, words};
use crate::lobby::picked;

/// The narrowest terminal that shows the detail beside the table.
const WIDE: u16 = 100;
const SPACING: u16 = 2;
pub(super) const SYMBOL: &str = "> ";
pub(super) const SYMBOL_WIDTH: u16 = 2;

pub(super) fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

pub(super) fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

pub(super) fn failure() -> Style {
    bold().fg(Color::Red)
}

pub(crate) fn render(console: &Console, frame: &mut Frame) {
    let block = Block::bordered()
        .padding(Padding::horizontal(1))
        .title(Span::styled(words::TITLE, bold().fg(Color::Cyan)));
    let inner = block.inner(frame.area());
    frame.render_widget(block, frame.area());
    let problem = words::problem(console);
    let under = console.refreshed.is_some() && problem.is_some();
    let [body, problem_area, status, actions, footer] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(if under { 3 } else { 0 }),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    if let Some(said) = words::status(console) {
        frame.render_widget(Line::from(Span::styled(said, bold())), status);
    }
    let keys = Span::styled(words::actions(console), dim());
    frame.render_widget(Line::from(keys), actions);
    footer_of(console, frame, footer);
    let problem = problem.map(|problem| Line::from(Span::styled(problem, failure())));
    match (console.refreshed, problem) {
        (None, None) => frame.render_widget(Line::from(words::LOADING), body),
        (None, Some(problem)) => {
            frame.render_widget(Paragraph::new(problem).wrap(Wrap { trim: false }), body);
        }
        (Some(_), problem) => {
            if let Some(problem) = problem {
                let lines = vec![Line::from(""), problem];
                frame.render_widget(
                    Paragraph::new(lines).wrap(Wrap { trim: false }),
                    problem_area,
                );
            }
            if console.sandboxes.is_empty() {
                frame.render_widget(Line::from(words::EMPTY), body);
            } else {
                listed(console, frame, body);
            }
        }
    }
}

fn footer_of(console: &Console, frame: &mut Frame, area: Rect) {
    let keys = match console.mode {
        Mode::Deleting(_) => words::DELETE_KEYS,
        Mode::List | Mode::Creating(_) | Mode::Setup(_) => words::KEYS,
    };
    frame.render_widget(Line::from(Span::styled(keys, dim())), area);
    if let Some(refreshed) = console.refreshed {
        let updated = words::updated(console.now.saturating_sub(refreshed));
        frame.render_widget(
            Line::from(Span::styled(updated, dim())).right_aligned(),
            area,
        );
    }
}

/// The table, with a refusal under its sandbox's row, and the selected sandbox's detail or the
/// deletion's prompt under it, or beside it on a wide terminal.
fn listed(console: &Console, frame: &mut Frame, area: Rect) {
    let rows: Vec<[String; 5]> = console.sandboxes.iter().map(words::cells).collect();
    let widths = words::widths(&rows).map(|width| u16::try_from(width).unwrap_or(u16::MAX));
    let wide = area.width >= WIDE;
    let table_width = widths.iter().sum::<u16>() + SPACING * 4 + SYMBOL_WIDTH;
    let refused = refused(console, if wide { table_width } else { area.width });
    let under_row = refused.as_ref().map_or(0, |(_, lines)| lines.len());
    let (table_area, detail_area) = if wide {
        let [table, _, detail] = Layout::horizontal([
            Constraint::Length(table_width),
            Constraint::Length(3),
            Constraint::Min(1),
        ])
        .areas(area);
        (table, detail)
    } else {
        let height = u16::try_from(rows.len() + 1 + under_row).unwrap_or(u16::MAX);
        let [table, _, detail] = Layout::vertical([
            Constraint::Length(height),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .areas(area);
        (table, detail)
    };
    let table = Table::new(
        rows.into_iter()
            .zip(&console.sandboxes)
            .enumerate()
            .map(|(at, (row, sandbox))| {
                let [name, state, default, reach, public] = row;
                let color = match sandbox.status {
                    SandboxStatus::Running => Color::Green,
                    SandboxStatus::Failed(_) => Color::Red,
                    _ => Color::Reset,
                };
                let state = Cell::new(state).style(Style::new().fg(color));
                let cells = [
                    Cell::new(name),
                    state,
                    default.into(),
                    reach.into(),
                    public.into(),
                ];
                let height = match &refused {
                    Some((refused_at, lines)) if *refused_at == at => 1 + lines.len(),
                    _ => 1,
                };
                Row::new(cells).height(u16::try_from(height).unwrap_or(1))
            }),
        widths.map(Constraint::Length),
    )
    .header(Row::new(words::HEADINGS).style(bold()))
    .column_spacing(SPACING)
    .highlight_symbol(SYMBOL)
    .row_highlight_style(picked());
    let mut state = TableState::default().with_selected(Some(console.selected));
    frame.render_stateful_widget(table, table_area, &mut state);
    if let Some((at, lines)) = refused {
        beside(frame, table_area, at.checked_sub(state.offset()), lines);
    }
    match &console.mode {
        Mode::Deleting(deletion) => deleting(deletion, frame, detail_area),
        Mode::List | Mode::Creating(_) | Mode::Setup(_) => detail(console, frame, detail_area),
    }
}

/// The refused sandbox's place in the table, and the refusal in lines that fit beside the
/// selection's symbol in `width`.
fn refused(console: &Console, width: u16) -> Option<(usize, Vec<String>)> {
    let (action, reason) = console.refusal.as_ref()?;
    let at = console
        .sandboxes
        .iter()
        .position(|sandbox| &sandbox.name == action.sandbox())?;
    let width = usize::from(width.saturating_sub(SYMBOL_WIDTH)).max(1);
    Some((at, wrapped(reason, width)))
}

/// The refusal on the lines its row keeps under itself, `shown` rows below the first one the
/// table shows, if it shows that row.
fn beside(frame: &mut Frame, table: Rect, shown: Option<usize>, lines: Vec<String>) {
    let Some(shown) = shown else {
        return;
    };
    let below_header_and_row = u16::try_from(shown + 2).unwrap_or(u16::MAX);
    let area = Rect {
        x: table.x.saturating_add(SYMBOL_WIDTH),
        y: table.y.saturating_add(below_header_and_row),
        width: table.width.saturating_sub(SYMBOL_WIDTH),
        height: u16::try_from(lines.len()).unwrap_or(u16::MAX),
    }
    .intersection(table);
    let lines: Vec<Line> = lines.into_iter().map(Line::from).collect();
    let style = failure().remove_modifier(Modifier::REVERSED);
    frame.render_widget(Paragraph::new(lines).style(style), area);
}

/// `text` in lines of at most `width` characters, broken between words.
pub(super) fn wrapped(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if line.chars().count() + 1 + word.chars().count() <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_owned()),
        }
    }
    lines
}

fn detail(console: &Console, frame: &mut Frame, area: Rect) {
    let Some(sandbox) = console.selection() else {
        return;
    };
    let mut lines = vec![Line::from(Span::styled(sandbox.name.to_string(), bold()))];
    let detail = words::detail(sandbox, console.catalog.as_ref());
    lines.extend(
        detail
            .into_iter()
            .map(|(label, value)| Line::from(format!("{label:<8} {value}"))),
    );
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

/// The name asked for before the sandbox is deleted, and the rule again when the one typed is
/// not its name.
fn deleting(deletion: &Deletion, frame: &mut Frame, area: Rect) {
    let mut lines = vec![
        Line::from(Span::styled(words::delete(&deletion.name), bold())),
        Line::from(words::DELETES),
        Line::from(""),
        Line::from(format!(
            "{}, or press Esc to keep it:",
            words::rule(&deletion.name)
        )),
        Line::from(format!("> {}", deletion.typed)),
    ];
    if deletion.wrong {
        let problem = format!("Problem: {}", words::not_it(&deletion.name));
        lines.extend([Line::from(""), Line::from(Span::styled(problem, failure()))]);
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

#[cfg(test)]
mod tests {
    use crate::console::tests::{REFUSED, WEB, listing, three};
    use crate::console::{Console, Event};
    use crate::lobby::{Key, drawn_at};

    fn at(cols: u16, rows: u16, console: &Console) -> String {
        drawn_at(console, cols, rows)
    }

    /// The index of the first line holding `wanted`.
    fn row(screen: &str, wanted: &str) -> usize {
        screen
            .lines()
            .position(|line| line.contains(wanted))
            .unwrap_or_else(|| panic!("no {wanted:?} in\n{screen}"))
    }

    /// A line without the frame and the space inside it.
    fn inside(line: &str) -> &str {
        line.trim_matches(|c: char| c == '│' || c.is_whitespace())
    }

    /// The index of the first line that is `wanted` alone inside the frame.
    fn alone(screen: &str, wanted: &str) -> usize {
        screen
            .lines()
            .position(|line| inside(line) == wanted)
            .unwrap_or_else(|| panic!("no {wanted:?} alone in\n{screen}"))
    }

    fn keys(console: &mut Console, keys: &[Key]) {
        for &key in keys {
            console.handle(Event::Key(key));
        }
    }

    const TABLE: [&str; 4] = [
        "  Name     State     Default  Reach address  Public",
        "> main     running   yes      192.168.1.40   2",
        "  work     sleeping           pending        0",
        "  scratch  failed                            0",
    ];

    const MAIN: [&str; 7] = [
        "main",
        "Image    Base (base)",
        "Size     Small (small)",
        "SSH      ssh -p 48291 main.adam@corral.example.com",
        "Reach    192.168.1.40 on 8080/tcp, 53/udp",
        "Public   5432/tcp  10.96.0.1:5432",
        "         8080/tcp  https://adam.corral.example",
    ];

    const ACTIONS: &str =
        "Enter: shell  w: wake  s: sleep  r: restart  *: default  x: delete  n: new";

    #[test]
    fn at_80_by_24_the_selected_sandboxs_detail_is_under_the_table() {
        let mut console = listing(three());
        console.handle(Event::Seconds(4));
        let screen = at(80, 24, &console);
        assert!(screen.contains(" Corral: your sandboxes "), "{screen}");
        let first = row(&screen, TABLE[0]);
        for (n, line) in TABLE.iter().enumerate() {
            assert_eq!(row(&screen, line), first + n, "{screen}");
        }
        let detail = alone(&screen, MAIN[0]);
        assert!(detail > first + TABLE.len(), "{screen}");
        for line in &MAIN[1..] {
            assert!(row(&screen, line) > detail, "{screen}");
        }
        let lines: Vec<&str> = screen.lines().collect();
        assert_eq!(inside(lines[21]), ACTIONS, "{screen}");
        let footer = lines[22];
        assert!(
            footer.starts_with("│ Up/Down: move  Tab: setup  Esc or q: leave "),
            "{screen}"
        );
        assert!(footer.ends_with(" updated 3 s ago │"), "{screen}");

        console.handle(Event::Key(Key::Down));
        let screen = at(80, 24, &console);
        for wanted in [
            "> work",
            "Image    ghcr.io/acme/tools:1",
            "Size     Large (large)",
            "SSH      ssh -p 48291 work.adam@corral.example.com",
            "Reach    address pending on 3000/tcp",
            "Public   none",
        ] {
            assert!(screen.contains(wanted), "no {wanted:?} in\n{screen}");
        }
        console.handle(Event::Key(Key::Down));
        let screen = at(80, 24, &console);
        assert!(screen.contains("Failed   ran out of memory"), "{screen}");
        assert!(screen.contains("Reach    none"), "{screen}");
    }

    #[test]
    fn at_120_by_40_the_detail_is_beside_the_table() {
        let console = listing(three());
        let screen = at(120, 40, &console);
        let beside = |table: &str, detail: &str| {
            screen
                .lines()
                .any(|line| line.contains(table) && line.contains(detail))
        };
        assert!(beside(TABLE[0], MAIN[0]), "{screen}");
        assert!(beside(TABLE[1], MAIN[1]), "{screen}");
        assert!(beside(TABLE[3], MAIN[3]), "{screen}");
        assert!(screen.contains(MAIN[6]), "{screen}");
        let narrow = at(80, 24, &console);
        assert!(
            !narrow
                .lines()
                .any(|line| line.contains("main     running") && line.contains("Image")),
            "{narrow}"
        );
    }

    #[test]
    fn with_no_sandbox_the_screen_says_what_to_do_next() {
        let console = listing(Vec::new());
        for (cols, rows) in [(80, 24), (120, 40)] {
            let screen = at(cols, rows, &console);
            assert!(
                screen.contains("No sandbox yet. Press n to make one."),
                "{screen}"
            );
            assert!(!screen.contains("Name     State"), "{screen}");
            assert!(!screen.contains("Enter: shell"), "{screen}");
            assert!(screen.contains("n: new"), "{screen}");
        }
    }

    #[test]
    fn loading_then_a_failed_load_show_what_happened() {
        let mut console = Console::new("adam", WEB);
        assert!(at(80, 24, &console).contains("Loading your sandboxes..."));
        console.handle(Event::Seconds(0));
        console.handle(Event::Loaded(Err("not signed in".to_owned())));
        let screen = at(80, 24, &console);
        assert!(
            screen.contains("Loading your sandboxes failed: not signed in"),
            "{screen}"
        );
        let mut console = listing(three());
        console.handle(Event::Seconds(6));
        console.handle(Event::Loaded(Err("not signed in".to_owned())));
        let screen = at(80, 24, &console);
        assert!(screen.contains("> main     running"), "{screen}");
        assert!(
            screen.contains("Could not refresh: not signed in. This is the last state Corral"),
            "{screen}"
        );
    }

    #[test]
    fn what_an_action_did_shows_on_the_status_line_above_the_keys() {
        let mut console = listing(three());
        keys(&mut console, &[Key::Char('s')]);
        console.handle(Event::Acted(Ok(())));
        let screen = at(80, 24, &console);
        let lines: Vec<&str> = screen.lines().collect();
        assert_eq!(inside(lines[20]), "main is going to sleep.", "{screen}");
        assert_eq!(inside(lines[21]), ACTIONS, "{screen}");
    }

    #[test]
    fn a_refusal_shows_under_its_row_in_lines_that_fit_the_table() {
        let long = "cannot wake sandbox work: at most 1 sandbox may run at a time; put another to \
                    sleep first";
        let mut console = listing(three());
        keys(&mut console, &[Key::Down, Key::Enter]);
        console.handle(Event::Acted(Err(long.to_owned())));
        for (cols, rows, said) in [
            (
                80,
                24,
                [
                    "cannot wake sandbox work: at most 1 sandbox may run at a time; put another",
                    "to sleep first",
                ],
            ),
            (
                120,
                40,
                [
                    "cannot wake sandbox work: at most 1 sandbox may",
                    "run at a time; put another to sleep first",
                ],
            ),
        ] {
            let screen = at(cols, rows, &console);
            let work = row(&screen, "> work     sleeping");
            assert_eq!(row(&screen, said[0]), work + 1, "{screen}");
            assert_eq!(row(&screen, said[1]), work + 2, "{screen}");
            assert_eq!(row(&screen, "scratch  failed"), work + 3, "{screen}");
            assert!(screen.contains("Image    ghcr.io/acme/tools:1"), "{screen}");
        }

        keys(&mut console, &[Key::Char('s')]);
        console.handle(Event::Acted(Err(REFUSED.to_owned())));
        let screen = at(80, 24, &console);
        assert_eq!(
            row(&screen, REFUSED),
            row(&screen, "> work") + 1,
            "{screen}"
        );
    }

    #[test]
    fn the_deletion_prompt_takes_the_details_place_with_its_rule() {
        let mut console = listing(three());
        keys(
            &mut console,
            &[Key::Down, Key::Down, Key::Char('x'), Key::Char('s')],
        );
        let screen = at(80, 24, &console);
        for wanted in [
            "Delete scratch?",
            "This deletes the sandbox and everything in its home directory.",
            "Type scratch to delete it, or press Esc to keep it:",
            "> s",
            "Enter: delete it  Esc: keep it",
        ] {
            assert!(screen.contains(wanted), "no {wanted:?} in\n{screen}");
        }
        for unwanted in ["Problem:", "Image    ", "Enter: shell"] {
            assert!(!screen.contains(unwanted), "{unwanted:?} in\n{screen}");
        }
        keys(&mut console, &[Key::Enter]);
        let screen = at(80, 24, &console);
        assert!(screen.contains("Problem: that is not scratch"), "{screen}");
    }

    #[test]
    #[ignore = "prints each screen, for a person to look at"]
    fn print_every_screen() {
        let mut failing = listing(three());
        failing.handle(Event::Seconds(6));
        failing.handle(Event::Loaded(Err("not signed in".to_owned())));
        let mut refused = listing(three());
        keys(&mut refused, &[Key::Down, Key::Enter]);
        refused.handle(Event::Seconds(4));
        refused.handle(Event::Acted(Err(
            "cannot wake sandbox work: at most 1 sandbox may run at a time".to_owned(),
        )));
        let mut slept = listing(three());
        keys(&mut slept, &[Key::Char('s')]);
        slept.handle(Event::Acted(Ok(())));
        let mut deleting = listing(three());
        keys(
            &mut deleting,
            &[Key::Down, Key::Char('x'), Key::Char('w'), Key::Enter],
        );
        let mut waking = listing(three());
        keys(&mut waking, &[Key::Down, Key::Enter]);
        waking.handle(Event::Seconds(13));
        for console in [
            listing(three()),
            failing,
            refused,
            slept,
            deleting,
            waking,
            listing(Vec::new()),
            Console::new("adam", WEB),
        ] {
            for (cols, rows) in [(80, 24), (120, 40)] {
                println!("{}\n", at(cols, rows, &console));
            }
        }
    }
}
