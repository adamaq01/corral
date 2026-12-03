//! The Setup screen: the member's entries, shared then their own, those a preset wrote under the
//! preset's name, each marked attached or not on one of their sandboxes, which Space changes. No
//! value shows: a secret says so, a file shows its path and a variable its name.

use corral_api::dto::SandboxDto;
use corral_api::setup_dto::{EntryDto, EntryKind};
use corral_core::domain::{SandboxName, Shared};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Color;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Padding, Paragraph, Wrap};
use uuid::Uuid;

use super::sandboxes::{SYMBOL, SYMBOL_WIDTH, bold, dim, failure, wrapped};
use super::{Action, Attachment, Console, Effect, Mode, words};
use crate::lobby::{Key, picked};

pub(crate) struct SetupScreen {
    /// As the API last listed them, grouped; none until a load brings them.
    pub(crate) entries: Option<Vec<EntryDto>>,
    /// Whose attachments show and change.
    pub(crate) sandbox: Option<SandboxName>,
    pub(crate) selected: usize,
    /// The sandbox highlighted while the picker is open.
    pub(crate) picking: Option<usize>,
}

/// What wrote an entry, which the screen lists it under, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Group {
    Shared,
    Preset(Preset),
    Yours,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Preset {
    Llm,
    Git,
    Mcp,
    Dotfiles,
}

impl Preset {
    const ALL: [Self; 4] = [Self::Llm, Self::Git, Self::Mcp, Self::Dotfiles];

    /// The variables, or the files in the home, its form in the web UI writes.
    fn writes(self) -> (EntryKind, &'static [&'static str]) {
        match self {
            Self::Llm => (
                EntryKind::Variable,
                &[
                    "ANTHROPIC_BASE_URL",
                    "ANTHROPIC_API_KEY",
                    "ANTHROPIC_AUTH_TOKEN",
                    "OPENAI_BASE_URL",
                    "OPENAI_API_KEY",
                ],
            ),
            Self::Git => (
                EntryKind::File,
                &[
                    ".gitconfig",
                    ".git-credentials",
                    ".ssh/id_ed25519",
                    ".ssh/id_ed25519.pub",
                ],
            ),
            Self::Mcp => (EntryKind::File, &[".config/corral-agents/mcp.json"]),
            Self::Dotfiles => (EntryKind::File, &[".config/corral-agents/dotfiles.json"]),
        }
    }
}

/// The admin's for a shared entry; else the preset's whose form writes its name or path.
pub(crate) fn group(entry: &EntryDto) -> Group {
    if entry.shared.is_some() {
        return Group::Shared;
    }
    let fields = &entry.entry;
    let written = |preset: &Preset| {
        let (kind, targets) = preset.writes();
        kind == fields.kind && targets.contains(&fields.target.as_str())
    };
    Preset::ALL
        .into_iter()
        .find(written)
        .map_or(Group::Yours, Group::Preset)
}

/// How an entry reaches a sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// Always, as the admin requires.
    Required,
    /// With a value of the sandbox's own in place of the entry's, or not.
    Attached {
        overridden: bool,
    },
    Detached,
}

pub(crate) fn held(entry: &EntryDto, sandbox: &SandboxName) -> Held {
    if entry.shared == Some(Shared::Required) {
        return Held::Required;
    }
    match entry.sandboxes.iter().find(|used| &used.sandbox == sandbox) {
        Some(used) => Held::Attached {
            overridden: used.overridden,
        },
        None => Held::Detached,
    }
}

impl SetupScreen {
    fn new(sandbox: Option<SandboxName>) -> Self {
        Self {
            entries: None,
            sandbox,
            selected: 0,
            picking: None,
        }
    }

    fn selection(&self) -> Option<&EntryDto> {
        self.entries.as_ref()?.get(self.selected)
    }

    /// Takes what a load brought: the entries grouped, the one selected kept where it still is;
    /// and lets go of the sandbox shown once it is no longer listed.
    pub(super) fn loaded(&mut self, entries: Option<Vec<EntryDto>>, sandboxes: &[SandboxDto]) {
        let listed = |name: &SandboxName| sandboxes.iter().any(|sandbox| &sandbox.name == name);
        if !self.sandbox.as_ref().is_none_or(listed) {
            self.sandbox = None;
        }
        let Some(mut entries) = entries else {
            return;
        };
        entries.sort_by_key(group);
        let selected = self.selection().map(|entry| entry.entry.id);
        let kept = selected.and_then(|id| entries.iter().position(|entry| entry.entry.id == id));
        self.selected = kept
            .unwrap_or(self.selected)
            .min(entries.len().saturating_sub(1));
        self.entries = Some(entries);
    }
}

impl Console {
    /// Shows the setup on `sandbox`, loading the entries.
    pub(super) fn open_setup(&mut self, sandbox: Option<SandboxName>) -> Option<Effect> {
        self.mode = Mode::Setup(SetupScreen::new(sandbox));
        self.reload()
    }

    pub(super) fn setup_key(&mut self, key: Key) -> Option<Effect> {
        let Mode::Setup(setup) = &mut self.mode else {
            return None;
        };
        if let Some(at) = setup.picking {
            let last = self.sandboxes.len().saturating_sub(1);
            match key {
                Key::Up | Key::Char('k') => setup.picking = Some(at.saturating_sub(1)),
                Key::Down | Key::Char('j') => setup.picking = Some((at + 1).min(last)),
                Key::Enter => {
                    setup.picking = None;
                    if let Some(sandbox) = self.sandboxes.get(at) {
                        setup.sandbox = Some(sandbox.name.clone());
                        self.selected = at;
                    }
                }
                Key::Esc | Key::Interrupt | Key::Left | Key::Backspace => setup.picking = None,
                _ => {}
            }
            return None;
        }
        let last = setup.entries.as_ref().map_or(0, Vec::len).saturating_sub(1);
        match key {
            Key::Esc | Key::Interrupt | Key::End | Key::Char('q') => return Some(self.leave()),
            Key::Tab => self.mode = Mode::List,
            Key::Up | Key::Char('k') => setup.selected = setup.selected.saturating_sub(1),
            Key::Down | Key::Char('j') => setup.selected = (setup.selected + 1).min(last),
            Key::Enter if !self.sandboxes.is_empty() => {
                let shown = setup.sandbox.as_ref();
                let at = shown.and_then(|name| self.sandboxes.iter().position(|s| &s.name == name));
                setup.picking = Some(at.unwrap_or(0));
            }
            Key::Char(' ') => {
                let at = setup.selected;
                return self.change(at, None);
            }
            _ => {}
        }
        None
    }

    /// Takes a typed answer on the Setup screen: `a` or `t` and an entry's number attach it or
    /// detach it; `setup` and a sandbox's number shows that one; Enter alone lists the sandboxes
    /// again, `q` leaves, and anything else says what can be typed.
    pub(super) fn answer_setup(&mut self, answer: &str) -> Option<Effect> {
        let parts: Vec<&str> = answer.split_whitespace().collect();
        match parts.as_slice() {
            [] => {
                self.mode = Mode::List;
                None
            }
            ["q"] => Some(self.leave()),
            ["setup"] => None,
            ["setup", number] => {
                self.pick(number)?;
                let name = self.selection().map(|sandbox| sandbox.name.clone());
                if let Mode::Setup(setup) = &mut self.mode {
                    setup.sandbox = name;
                }
                None
            }
            ["a", number] => self.change_numbered(number, true),
            ["t", number] => self.change_numbered(number, false),
            _ => {
                self.help = true;
                None
            }
        }
    }

    fn change_numbered(&mut self, number: &str, attach: bool) -> Option<Effect> {
        let Mode::Setup(setup) = &self.mode else {
            return None;
        };
        let count = setup.entries.as_ref().map_or(0, Vec::len);
        match number.parse::<usize>() {
            Ok(n) if (1..=count).contains(&n) => self.change(n - 1, Some(attach)),
            _ => {
                self.help = true;
                None
            }
        }
    }

    /// Attaches the entry at `at` to the sandbox shown, or detaches it, as `attach` says or else
    /// the other way from how it is there; never one the admin requires.
    fn change(&mut self, at: usize, attach: Option<bool>) -> Option<Effect> {
        let Mode::Setup(setup) = &self.mode else {
            return None;
        };
        let sandbox = setup.sandbox.clone()?;
        let entry = setup.entries.as_ref()?.get(at)?;
        let attach = match (held(entry, &sandbox), attach) {
            (Held::Required, _) => return None,
            (_, Some(attach)) => attach,
            (held, None) => held == Held::Detached,
        };
        let on = Attachment {
            sandbox,
            id: entry.entry.id,
            entry: words::entry(entry),
        };
        let action = if attach {
            Action::Attach(on)
        } else {
            Action::Detach(on)
        };
        (!self.busy()).then(|| self.start(action))
    }
}

/// The entry an attachment's refusal is about, and the refusal.
fn refused(console: &Console) -> Option<(Uuid, &str)> {
    match console.refusal.as_ref()? {
        (Action::Attach(on) | Action::Detach(on), reason) => Some((on.id, reason.as_str())),
        _ => None,
    }
}

pub(crate) fn render(console: &Console, setup: &SetupScreen, frame: &mut Frame) {
    let block = Block::bordered()
        .padding(Padding::horizontal(1))
        .title(Span::styled(words::SETUP_TITLE, bold().fg(Color::Cyan)));
    let inner = block.inner(frame.area());
    frame.render_widget(block, frame.area());
    let problem = words::problem(console);
    let under = setup.entries.is_some() && problem.is_some();
    let web = words::web(&console.web);
    let web_height = if web.chars().count() <= usize::from(inner.width) {
        1
    } else {
        2
    };
    let [body, problem_area, status, actions, footer, web_area] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(if under { 3 } else { 0 }),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(web_height),
    ])
    .areas(inner);
    if let Some(said) = words::status(console) {
        frame.render_widget(Line::from(Span::styled(said, bold())), status);
    }
    let acting = Span::styled(words::setup_actions(console, setup), dim());
    frame.render_widget(Line::from(acting), actions);
    let keys = if setup.picking.is_some() {
        words::PICK_KEYS
    } else {
        words::SETUP_KEYS
    };
    frame.render_widget(Line::from(Span::styled(keys, dim())), footer);
    if let (Some(_), Some(refreshed)) = (&setup.entries, console.refreshed) {
        let updated = words::updated(console.now.saturating_sub(refreshed));
        frame.render_widget(
            Line::from(Span::styled(updated, dim())).right_aligned(),
            footer,
        );
    }
    frame.render_widget(
        Paragraph::new(Span::styled(web, dim())).wrap(Wrap { trim: true }),
        web_area,
    );
    let problem = problem.map(|problem| Line::from(Span::styled(problem, failure())));
    let Some(entries) = &setup.entries else {
        let said = problem.unwrap_or_else(|| Line::from(words::LOADING_SETUP));
        frame.render_widget(Paragraph::new(said).wrap(Wrap { trim: false }), body);
        return;
    };
    if let Some(problem) = problem {
        let lines = vec![Line::from(""), problem];
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: false }),
            problem_area,
        );
    }
    match setup.picking {
        Some(at) => picker(console, at, frame, body),
        None => listed(console, setup, entries, frame, body),
    }
}

/// The sandbox shown, then the entries under their groups, each with what else there is to know
/// of it beside it, or under it when that does not fit, and a refusal under its entry.
fn listed(
    console: &Console,
    setup: &SetupScreen,
    entries: &[EntryDto],
    frame: &mut Frame,
    area: Rect,
) {
    let [sandbox, _, area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(area);
    let shown = words::setup_sandbox(console, setup, false);
    frame.render_widget(Line::from(Span::styled(shown, bold())), sandbox);
    if entries.is_empty() {
        frame.render_widget(Line::from(words::NO_ENTRY), area);
        return;
    }
    let rows: Vec<[String; 4]> = entries
        .iter()
        .map(|entry| words::entry_cells(entry, setup.sandbox.as_ref()))
        .collect();
    let widths = words::entry_widths(&rows);
    let width = usize::from(area.width.saturating_sub(SYMBOL_WIDTH));
    let refused = refused(console);
    let mut items = Vec::new();
    let mut group = None;
    let mut selected = 0;
    for (at, (entry, cells)) in entries.iter().zip(&rows).enumerate() {
        let of = self::group(entry);
        if group != Some(of) {
            items.push(ListItem::new(Line::styled(words::heading(of), bold())));
            group = Some(of);
        }
        if at == setup.selected {
            selected = items.len();
        }
        let row = words::entry_row(cells, widths);
        let notes = &cells[3];
        let lines = if notes.is_empty() {
            vec![Line::from(row.trim_end().to_owned())]
        } else if row.chars().count() + 2 + notes.chars().count() <= width {
            vec![Line::from(format!("{row}  {notes}"))]
        } else {
            vec![
                Line::from(row.trim_end().to_owned()),
                Line::from(format!("    {notes}")),
            ]
        };
        items.push(ListItem::new(lines));
        if let Some((_, reason)) = refused.filter(|&(id, _)| id == entry.entry.id) {
            let lines = wrapped(reason, width.saturating_sub(4).max(1))
                .into_iter()
                .map(|line| Line::from(format!("    {line}")));
            items.push(ListItem::new(lines.collect::<Vec<_>>()).style(failure()));
        }
    }
    let list = List::new(items)
        .highlight_symbol(SYMBOL)
        .highlight_style(picked());
    let mut state = ListState::default().with_selected(Some(selected));
    frame.render_stateful_widget(list, area, &mut state);
}

/// The member's sandboxes to choose from, the one at `at` highlighted.
fn picker(console: &Console, at: usize, frame: &mut Frame, area: Rect) {
    let [question, _, area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(area);
    frame.render_widget(Line::from(words::CHOOSE), question);
    let names = console
        .sandboxes
        .iter()
        .map(|sandbox| sandbox.name.as_str());
    let width = names.map(str::len).max().unwrap_or(0);
    let items: Vec<ListItem> = console
        .sandboxes
        .iter()
        .map(|sandbox| {
            let state = words::state(&sandbox.status);
            ListItem::new(format!("{:<width$}  {state}", sandbox.name.as_str()))
        })
        .collect();
    let list = List::new(items)
        .highlight_symbol(SYMBOL)
        .highlight_style(picked());
    let highlighted = at.min(console.sandboxes.len().saturating_sub(1));
    let mut state = ListState::default().with_selected(Some(highlighted));
    frame.render_stateful_widget(list, area, &mut state);
}

#[cfg(test)]
mod tests {
    use corral_core::fakes::sandbox_name;

    use crate::console::tests::{
        REFUSED, VALUES, entries, entry_id, listing, loaded, loaded_setup, setting_up, three,
    };
    use crate::console::{Action, Attachment, Console, Effect, Event};
    use crate::lobby::{Key, Lines, Program, View, drawn_at};

    fn keys(console: &mut Console, keys: &[Key]) -> Vec<Effect> {
        keys.iter()
            .filter_map(|&key| console.handle(Event::Key(key)))
            .collect()
    }

    /// A line without the frame and the space inside it.
    fn inside(line: &str) -> &str {
        line.trim_matches(|c: char| c == '│' || c.is_whitespace())
    }

    fn framed(screen: &str) -> Vec<&str> {
        screen.lines().map(inside).collect()
    }

    /// Whether `wanted` are lines of the screen one after the other.
    fn in_turn(screen: &str, wanted: &[&str]) -> bool {
        let lines = framed(screen);
        lines.windows(wanted.len()).any(|window| window == wanted)
    }

    fn attachment(n: u8, entry: &str, sandbox: &str) -> Attachment {
        Attachment {
            sandbox: sandbox_name(sandbox),
            id: entry_id(n),
            entry: entry.to_owned(),
        }
    }

    const ON_MAIN: [&str; 15] = [
        "Sandbox: main",
        "",
        "Shared",
        "> =   GATEWAY_URL          variable, set     Required by your admin",
        "[ ] OPENAI_BASE_URL      variable, set     Yours takes its place",
        "LLM providers (preset)",
        "[x] ANTHROPIC_API_KEY    variable, secret",
        "[x] OPENAI_BASE_URL      variable, set",
        "Yours, in place of the shared one; overridden here",
        "Git identity (preset)",
        "[x] ~/.git-credentials   file, secret",
        "[ ] ~/.gitconfig         file",
        "Yours",
        "[x] ~/.config/tool.toml  file, template",
        "[ ] EDITOR               variable, set",
    ];

    #[test]
    fn tab_shows_the_setup_on_the_selected_sandbox_and_goes_back() {
        let mut console = listing(three());
        keys(&mut console, &[Key::Down]);
        assert_eq!(keys(&mut console, &[Key::Tab]), [Effect::LoadSetup]);
        let screen = drawn_at(&console, 80, 24);
        assert!(screen.contains(" Corral: your setup "), "{screen}");
        assert!(screen.contains("Loading your setup..."), "{screen}");
        console.handle(loaded_setup(three(), entries()));
        let screen = drawn_at(&console, 80, 24);
        assert!(screen.contains("Sandbox: work"), "{screen}");
        assert!(!screen.contains("Loading"), "{screen}");

        assert_eq!(keys(&mut console, &[Key::Tab]), []);
        let screen = drawn_at(&console, 80, 24);
        assert!(screen.contains("> work     sleeping"), "{screen}");
        assert!(screen.contains("Tab: setup"), "{screen}");
        assert_eq!(console.handle(Event::Seconds(6)), Some(Effect::Load));
    }

    #[test]
    fn at_80_by_24_the_entries_are_grouped_and_a_note_too_long_goes_under_its_entry() {
        let mut console = setting_up();
        console.handle(Event::Seconds(4));
        let screen = drawn_at(&console, 80, 24);
        assert!(in_turn(&screen, &ON_MAIN), "{screen}");
        let lines = framed(&screen);
        assert_eq!(
            &lines[19..23],
            [
                "Space: attach or detach  Enter: choose the sandbox",
                "Up/Down: move  Tab: sandboxes  Esc or q: leave               updated 3 s ago",
                "Make entries, presets and overrides in the web UI:",
                "https://corral.example.com/setup",
            ],
            "{screen}"
        );
    }

    #[test]
    fn at_120_by_40_every_note_is_beside_its_entry() {
        let console = setting_up();
        let screen = drawn_at(&console, 120, 40);
        let beside = "[x] OPENAI_BASE_URL      variable, set     Yours, in place of the shared one; \
                      overridden here";
        let wide: Vec<&str> = ON_MAIN
            .iter()
            .copied()
            .filter(|line| !line.starts_with("[x] OPENAI") && !line.starts_with("Yours,"))
            .collect();
        assert!(in_turn(&screen, &wide[..7]), "{screen}");
        assert!(in_turn(&screen, &[beside, wide[7]]), "{screen}");
        assert!(
            screen.contains(
                "Make entries, presets and overrides in the web UI: https://corral.example.com/setup"
            ),
            "{screen}"
        );
    }

    #[test]
    fn no_value_shows_only_what_each_entry_is() {
        let mut console = setting_up();
        let mut lines = Lines::new();
        let shown = [
            drawn_at(&console, 80, 24),
            drawn_at(&console, 120, 40),
            lines.show(&console),
        ];
        for shown in &shown {
            for value in VALUES {
                assert!(!shown.contains(value), "{value} in\n{shown}");
            }
        }
        keys(&mut console, &[Key::Enter]);
        let picking = drawn_at(&console, 80, 24);
        for value in VALUES {
            assert!(!picking.contains(value), "{value} in\n{picking}");
        }
    }

    #[test]
    fn space_attaches_an_entry_detached_from_the_sandbox_and_detaches_one_attached() {
        let mut console = setting_up();
        keys(&mut console, &[Key::Down, Key::Down]);
        let detach = Action::Detach(attachment(6, "ANTHROPIC_API_KEY", "main"));
        assert_eq!(keys(&mut console, &[Key::Char(' ')]), [Effect::Act(detach)]);
        assert_eq!(
            console.handle(Event::Acted(Ok(()))),
            Some(Effect::LoadSetup)
        );
        let said = "ANTHROPIC_API_KEY is detached from main.";
        assert!(drawn_at(&console, 80, 24).contains(said));

        keys(&mut console, &[Key::Down, Key::Down, Key::Char('j')]);
        let attach = Action::Attach(attachment(5, "~/.gitconfig", "main"));
        assert_eq!(keys(&mut console, &[Key::Char(' ')]), [Effect::Act(attach)]);
        console.handle(Event::Acted(Ok(())));
        assert!(drawn_at(&console, 80, 24).contains("~/.gitconfig is attached to main."));
    }

    #[test]
    fn a_required_entry_is_never_toggled_and_says_who_requires_it() {
        let mut console = setting_up();
        assert_eq!(keys(&mut console, &[Key::Char(' ')]), []);
        assert!(console.pending.is_none());
        let screen = drawn_at(&console, 80, 24);
        assert!(in_turn(&screen, &ON_MAIN[3..5]), "{screen}");
        keys(&mut console, &[Key::Enter, Key::Down, Key::Enter]);
        assert_eq!(keys(&mut console, &[Key::Up, Key::Char(' ')]), []);
        let screen = drawn_at(&console, 80, 24);
        assert!(
            screen.contains("> =   GATEWAY_URL          variable, set     Required by your admin"),
            "{screen}"
        );
    }

    #[test]
    fn an_offered_entry_with_the_members_own_in_its_place_says_so_and_so_does_theirs() {
        let mut console = setting_up();
        keys(&mut console, &[Key::Enter, Key::Down, Key::Enter]);
        let screen = drawn_at(&console, 120, 40);
        for wanted in [
            "Sandbox: work",
            "[x] OPENAI_BASE_URL      variable, set     Yours takes its place",
            "[ ] OPENAI_BASE_URL      variable, set     Yours, in place of the shared one",
        ] {
            assert!(screen.contains(wanted), "no {wanted:?} in\n{screen}");
        }
        assert!(!screen.contains("overridden here"), "{screen}");
    }

    #[test]
    fn enter_opens_a_picker_whose_choice_is_the_sandbox_shown_and_esc_keeps_it() {
        let mut console = setting_up();
        assert_eq!(keys(&mut console, &[Key::Enter]), []);
        let screen = drawn_at(&console, 80, 24);
        for wanted in [
            "Choose the sandbox to attach entries to:",
            "> main     running",
            "work     sleeping",
            "Up/Down: move  Enter: choose  Esc: back",
        ] {
            assert!(screen.contains(wanted), "no {wanted:?} in\n{screen}");
        }
        assert!(!screen.contains("Space: attach"), "{screen}");
        keys(&mut console, &[Key::Down, Key::Esc]);
        let screen = drawn_at(&console, 80, 24);
        assert!(screen.contains("Sandbox: main"), "{screen}");
        assert_eq!(console.done(), None);

        assert_eq!(keys(&mut console, &[Key::Enter, Key::Down, Key::Enter]), []);
        let screen = drawn_at(&console, 80, 24);
        assert!(screen.contains("Sandbox: work"), "{screen}");
        assert!(screen.contains("[ ] ~/.git-credentials"), "{screen}");
        keys(&mut console, &[Key::Tab]);
        assert!(drawn_at(&console, 80, 24).contains("> work     sleeping"));
    }

    #[test]
    fn one_change_runs_at_a_time_and_a_refusal_shows_under_its_entry_until_the_next_key() {
        let mut console = setting_up();
        keys(&mut console, &[Key::Down; 5]);
        let attach = Action::Attach(attachment(5, "~/.gitconfig", "main"));
        assert_eq!(keys(&mut console, &[Key::Char(' ')]), [Effect::Act(attach)]);
        assert_eq!(keys(&mut console, &[Key::Up, Key::Char(' ')]), []);
        assert!(drawn_at(&console, 80, 24).contains("Still working..."));
        keys(&mut console, &[Key::Down]);
        let refused = "invalid: file .gitconfig would break the template ~/.config/tool.toml";
        assert_eq!(console.handle(Event::Acted(Err(refused.to_owned()))), None);
        let screen = drawn_at(&console, 80, 24);
        let lines = framed(&screen);
        let row = lines
            .iter()
            .position(|line| line.starts_with("> [ ] ~/.gitconfig"))
            .unwrap_or_else(|| panic!("no row in\n{screen}"));
        assert_eq!(lines[row + 1], refused, "{screen}");
        keys(&mut console, &[Key::Up]);
        assert!(!drawn_at(&console, 80, 24).contains(refused));
    }

    #[test]
    fn a_refusal_whose_row_is_on_the_other_screen_shows_on_the_status_line() {
        let mut console = listing(three());
        keys(&mut console, &[Key::Char('s'), Key::Tab]);
        console.handle(loaded_setup(three(), entries()));
        console.handle(Event::Acted(Err(REFUSED.to_owned())));
        let screen = drawn_at(&console, 80, 24);
        assert_eq!(framed(&screen)[18], REFUSED, "{screen}");
    }

    #[test]
    fn a_refresh_keeps_the_entry_selected_and_lets_go_of_a_sandbox_no_longer_listed() {
        let mut console = setting_up();
        keys(&mut console, &[Key::Down; 7]);
        assert_eq!(console.handle(Event::Seconds(5)), None);
        assert_eq!(console.handle(Event::Seconds(6)), Some(Effect::LoadSetup));
        let mut fewer = entries();
        fewer.remove(5);
        fewer.reverse();
        console.handle(loaded_setup(three(), fewer));
        let screen = drawn_at(&console, 80, 24);
        assert!(screen.contains("> [ ] EDITOR"), "{screen}");
        assert!(!screen.contains("ANTHROPIC_API_KEY"), "{screen}");

        let mut without_main = three();
        without_main.remove(0);
        console.handle(loaded_setup(without_main, entries()));
        let screen = drawn_at(&console, 80, 24);
        assert!(
            screen.contains("Press Enter to choose the sandbox."),
            "{screen}"
        );
        assert!(screen.contains("> EDITOR"), "{screen}");
        assert_eq!(keys(&mut console, &[Key::Char(' ')]), []);
    }

    #[test]
    fn with_no_entry_or_no_sandbox_the_screen_says_what_to_do_next() {
        let mut console = listing(three());
        keys(&mut console, &[Key::Tab]);
        console.handle(loaded_setup(three(), Vec::new()));
        let screen = drawn_at(&console, 80, 24);
        assert!(
            screen.contains("No entry yet. Make one in the web UI, at the address below."),
            "{screen}"
        );
        assert_eq!(keys(&mut console, &[Key::Char(' ')]), []);

        let mut console = listing(Vec::new());
        keys(&mut console, &[Key::Tab]);
        console.handle(loaded_setup(Vec::new(), entries()));
        let screen = drawn_at(&console, 80, 24);
        assert!(
            screen.contains("No sandbox yet. Press Tab, then n to make one."),
            "{screen}"
        );
        assert!(
            screen.contains("> GATEWAY_URL          variable, set     Required by your admin"),
            "{screen}"
        );
        assert!(!screen.contains("Space: attach"), "{screen}");
        assert_eq!(keys(&mut console, &[Key::Char(' '), Key::Enter]), []);
        assert!(!drawn_at(&console, 80, 24).contains("Choose the sandbox"));
    }

    #[test]
    fn a_failed_load_of_the_setup_says_so_in_its_place_then_under_the_entries() {
        let mut console = listing(three());
        keys(&mut console, &[Key::Tab]);
        console.handle(Event::Loaded(Err("not signed in".to_owned())));
        let screen = drawn_at(&console, 80, 24);
        assert!(
            screen.contains("Loading your setup failed: not signed in"),
            "{screen}"
        );
        console.handle(Event::Seconds(6));
        console.handle(loaded_setup(three(), entries()));
        console.handle(Event::Seconds(12));
        console.handle(Event::Loaded(Err("not signed in".to_owned())));
        let screen = drawn_at(&console, 80, 24);
        assert!(screen.contains("> =   GATEWAY_URL"), "{screen}");
        assert!(
            screen.contains("Could not refresh: not signed in. This is the last state Corral"),
            "{screen}"
        );
        console.handle(loaded(three()));
        assert!(drawn_at(&console, 80, 24).contains("> =   GATEWAY_URL"));
    }

    #[test]
    #[ignore = "prints each screen, for a person to look at"]
    fn print_every_screen() {
        let mut picking = setting_up();
        keys(&mut picking, &[Key::Enter]);
        let mut refused = setting_up();
        keys(&mut refused, &[Key::Down; 5]);
        keys(&mut refused, &[Key::Char(' ')]);
        refused.handle(Event::Acted(Err(
            "invalid: file .gitconfig would break the template ~/.config/tool.toml".to_owned(),
        )));
        for console in [setting_up(), picking, refused] {
            for (cols, rows) in [(80, 24), (120, 40)] {
                println!("{}\n", drawn_at(&console, cols, rows));
            }
        }
    }
}
