//! The Sandboxes screen: the member's sandboxes in a table, with the selected one's detail under
//! it, or beside it on a wide terminal.

use corral_core::domain::SandboxStatus;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Padding, Paragraph, Row, Table, TableState, Wrap};

use super::{Console, words};
use crate::lobby::picked;

/// The narrowest terminal that shows the detail beside the table.
const WIDE: u16 = 100;
const SPACING: u16 = 2;
const SYMBOL: &str = "> ";
const SYMBOL_WIDTH: u16 = 2;

fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

fn failure() -> Style {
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
    let [body, problem_area, footer] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(if under { 3 } else { 0 }),
        Constraint::Length(1),
    ])
    .areas(inner);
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
    frame.render_widget(Line::from(Span::styled(words::KEYS, dim())), area);
    if let Some(refreshed) = console.refreshed {
        let updated = words::updated(console.now.saturating_sub(refreshed));
        frame.render_widget(
            Line::from(Span::styled(updated, dim())).right_aligned(),
            area,
        );
    }
}

/// The table, and the selected sandbox's detail under it, or beside it on a wide terminal.
fn listed(console: &Console, frame: &mut Frame, area: Rect) {
    let rows: Vec<[String; 5]> = console.sandboxes.iter().map(words::cells).collect();
    let widths = words::widths(&rows).map(|width| u16::try_from(width).unwrap_or(u16::MAX));
    let (table_area, detail_area) = if area.width >= WIDE {
        let width = widths.iter().sum::<u16>() + SPACING * 4 + SYMBOL_WIDTH;
        let [table, _, detail] = Layout::horizontal([
            Constraint::Length(width),
            Constraint::Length(3),
            Constraint::Min(1),
        ])
        .areas(area);
        (table, detail)
    } else {
        let height = u16::try_from(rows.len() + 1).unwrap_or(u16::MAX);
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
            .map(|(row, sandbox)| {
                let [name, state, default, reach, public] = row;
                let color = match sandbox.status {
                    SandboxStatus::Running => Color::Green,
                    SandboxStatus::Failed(_) => Color::Red,
                    _ => Color::Reset,
                };
                let state = Cell::new(state).style(Style::new().fg(color));
                Row::new([
                    Cell::new(name),
                    state,
                    default.into(),
                    reach.into(),
                    public.into(),
                ])
            }),
        widths.map(Constraint::Length),
    )
    .header(Row::new(words::HEADINGS).style(bold()))
    .column_spacing(SPACING)
    .highlight_symbol(SYMBOL)
    .row_highlight_style(picked());
    let mut state = TableState::default().with_selected(Some(console.selected));
    frame.render_stateful_widget(table, table_area, &mut state);
    if let Some(sandbox) = console.selection() {
        let mut lines = vec![Line::from(Span::styled(sandbox.name.to_string(), bold()))];
        let detail = words::detail(sandbox, console.catalog.as_ref());
        lines.extend(
            detail
                .into_iter()
                .map(|(label, value)| Line::from(format!("{label:<8} {value}"))),
        );
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: false }),
            detail_area,
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::console::Console;
    use crate::console::Event;
    use crate::console::tests::{listing, three};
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

    /// The index of the first line that is `wanted` alone inside the frame.
    fn alone(screen: &str, wanted: &str) -> usize {
        screen
            .lines()
            .position(|line| line.trim_matches(|c: char| c == '│' || c.is_whitespace()) == wanted)
            .unwrap_or_else(|| panic!("no {wanted:?} alone in\n{screen}"))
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
        let footer = screen.lines().nth(22).unwrap();
        assert!(
            footer.starts_with("│ Up/Down: move  Esc or q: leave "),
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
        }
    }

    #[test]
    fn loading_then_a_failed_load_show_what_happened() {
        let mut console = Console::new();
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
    #[ignore = "prints each screen, for a person to look at"]
    fn print_every_screen() {
        let mut failing = listing(three());
        failing.handle(Event::Seconds(6));
        failing.handle(Event::Loaded(Err("not signed in".to_owned())));
        for console in [
            listing(three()),
            failing,
            listing(Vec::new()),
            Console::new(),
        ] {
            for (cols, rows) in [(80, 24), (120, 40)] {
                println!("{}\n", at(cols, rows, &console));
            }
        }
    }
}
