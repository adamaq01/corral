//! The console: a member's sandboxes on the terminal of a session that runs `corral-console`,
//! full screen or on lines, read through the public API as the login's member.

mod lines;
mod run;
mod sandboxes;
mod words;

use corral_api::dto::{CatalogDto, SandboxDto};
use ratatui::Frame;
use russh::ChannelId;

use self::run::ConsoleRun;
use crate::link::Link;
use crate::lobby::{self, Key, Outcome, Passed, Program, Shown};
use crate::member::MemberClient;
use crate::relay::FromClient;
use crate::session::Terminal;

/// Seconds between the end of one load and the next.
const REFRESH: u64 = 5;

pub(crate) struct Console {
    /// As the API last listed them.
    pub(crate) sandboxes: Vec<SandboxDto>,
    pub(crate) catalog: Option<CatalogDto>,
    pub(crate) selected: usize,
    /// Seconds since it opened.
    pub(crate) now: u64,
    /// When the list last arrived: none until a load succeeds.
    pub(crate) refreshed: Option<u64>,
    load: Load,
    /// Why the last load failed, until one succeeds.
    pub(crate) problem: Option<String>,
    /// Whether the lines show what can be typed, until the next answer.
    pub(crate) help: bool,
    ended: Option<Outcome>,
}

/// Where loading the list is.
#[derive(Clone, Copy)]
enum Load {
    Due,
    Running,
    /// At this second.
    Ended(u64),
}

pub(crate) enum Event {
    Key(Key),
    /// A line typed on lines.
    Answer(String),
    /// The sandboxes and the catalog, or why not.
    Loaded(Result<Box<Loaded>, String>),
    /// Seconds since it opened.
    Seconds(u64),
}

pub(crate) struct Loaded {
    pub(crate) sandboxes: Vec<SandboxDto>,
    pub(crate) catalog: CatalogDto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    Load,
    Leave,
}

impl Console {
    pub(crate) fn new() -> Self {
        Self {
            sandboxes: Vec::new(),
            catalog: None,
            selected: 0,
            now: 0,
            refreshed: None,
            load: Load::Due,
            problem: None,
            help: false,
            ended: None,
        }
    }

    pub(crate) fn selection(&self) -> Option<&SandboxDto> {
        self.sandboxes.get(self.selected)
    }

    pub(crate) fn handle(&mut self, event: Event) -> Option<Effect> {
        match event {
            Event::Key(key) => self.key(key),
            Event::Answer(answer) => self.answer(answer.trim()),
            Event::Loaded(loaded) => {
                self.loaded(loaded);
                None
            }
            Event::Seconds(seconds) => {
                self.now = seconds;
                let due = match self.load {
                    Load::Due => true,
                    Load::Running => false,
                    Load::Ended(at) => seconds >= at + REFRESH,
                };
                due.then(|| {
                    self.load = Load::Running;
                    Effect::Load
                })
            }
        }
    }

    fn key(&mut self, key: Key) -> Option<Effect> {
        match key {
            Key::Esc | Key::Interrupt | Key::End | Key::Char('q') => Some(self.leave()),
            Key::Up | Key::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                None
            }
            Key::Down | Key::Char('j') => {
                self.selected = (self.selected + 1).min(self.sandboxes.len().saturating_sub(1));
                None
            }
            _ => None,
        }
    }

    /// Takes a typed answer: `q` leaves, Enter alone lists the sandboxes again, and anything
    /// else says what can be typed.
    fn answer(&mut self, answer: &str) -> Option<Effect> {
        match answer {
            "q" => Some(self.leave()),
            "" => {
                self.help = false;
                None
            }
            _ => {
                self.help = true;
                None
            }
        }
    }

    /// Takes the list, keeping the sandbox selected where it is still listed.
    fn loaded(&mut self, loaded: Result<Box<Loaded>, String>) {
        self.load = Load::Ended(self.now);
        let Loaded { sandboxes, catalog } = match loaded {
            Ok(loaded) => *loaded,
            Err(reason) => {
                self.problem = Some(reason);
                return;
            }
        };
        let name = self.selection().map(|sandbox| sandbox.name.clone());
        let kept = name.and_then(|name| sandboxes.iter().position(|sandbox| sandbox.name == name));
        self.selected = kept
            .unwrap_or(self.selected)
            .min(sandboxes.len().saturating_sub(1));
        self.sandboxes = sandboxes;
        self.catalog = Some(catalog);
        self.refreshed = Some(self.now);
        self.problem = None;
    }

    fn leave(&mut self) -> Effect {
        self.ended = Some(Outcome::Left);
        Effect::Leave
    }
}

impl Program for Console {
    type Event = Event;
    type Effect = Effect;

    fn handle(&mut self, event: Event) -> Vec<Effect> {
        Console::handle(self, event).into_iter().collect()
    }

    fn key(key: Key) -> Event {
        Event::Key(key)
    }

    fn answer(line: String) -> Event {
        Event::Answer(line)
    }

    fn render(&self, frame: &mut Frame) {
        sandboxes::render(self, frame);
    }

    fn intro(&self) -> String {
        lines::intro()
    }

    fn shown(&self) -> Shown {
        lines::shown(self)
    }

    fn tick(&self) -> bool {
        true
    }

    fn done(&self) -> Option<Outcome> {
        self.ended
    }
}

/// Runs the console on the session's terminal, or on lines without one, until the person leaves.
pub(crate) async fn open(
    link: &Link,
    id: ChannelId,
    terminal: &mut Terminal,
    env: &[(String, String)],
    from_client: &mut FromClient,
) -> Passed {
    let client = match MemberClient::open(link.server().clone(), &link.username).await {
        Ok(client) => client,
        Err(error) => return Passed::Refused(run::said(error)),
    };
    let mut console = Console::new();
    let runner = ConsoleRun::new(client);
    match lobby::on_terminal(&mut console, &runner, link, id, terminal, env, from_client).await {
        Some(_) => Passed::Left,
        None => Passed::Gone,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use corral_api::dto::{CatalogDto, SandboxDto};
    use serde_json::{Value, json};

    use super::{Console, Effect, Event, Loaded};
    use crate::lobby::{Key, Outcome, Program};

    pub(crate) const UNREACHABLE: &str =
        "Corral cannot be reached right now; try again in a moment";

    pub(crate) fn port(number: u16, protocol: &str) -> Value {
        json!({ "number": number, "protocol": protocol })
    }

    /// A sandbox of adam's as the API lists it, with what `more` sets.
    pub(crate) fn sandbox(name: &str, more: Value) -> SandboxDto {
        let mut written = json!({
            "name": name,
            "image": "base",
            "size": "small",
            "isDefault": false,
            "state": "running",
            "ssh": { "username": format!("{name}.adam"), "host": "corral.example.com", "port": 48291 },
            "createdAt": "2026-12-01T10:00:00Z",
            "staleSetup": false,
            "deleteAt": null,
            "repository": null,
            "reach": null,
            "exposures": { "ports": [], "privateAddress": null, "needsRestart": false },
        });
        let Value::Object(more) = more else {
            panic!("not fields: {more}");
        };
        for (field, value) in more {
            written[field] = value;
        }
        serde_json::from_value(written).unwrap()
    }

    /// `main`, the default, running with reach and two public ports; `work`, sleeping, from an
    /// image of its own and waiting for an address; and `scratch`, failed.
    pub(crate) fn three() -> Vec<SandboxDto> {
        let exposed = |port: Value, hostname: Value, kind: &str| {
            json!({
                "port": port,
                "kind": kind,
                "hostname": hostname,
                "origin": null,
                "insecure": false,
                "audience": null,
                "pending": false,
                "removing": false,
            })
        };
        vec![
            sandbox(
                "main",
                json!({
                    "isDefault": true,
                    "reach": {
                        "requested": [port(8080, "tcp"), port(53, "udp")],
                        "ports": [port(8080, "tcp"), port(53, "udp")],
                        "address": "192.168.1.40",
                        "pending": false,
                        "stale": false,
                    },
                    "exposures": {
                        "ports": [
                            exposed(port(5432, "tcp"), Value::Null, "private"),
                            exposed(port(8080, "tcp"), json!("adam.corral.example"), "hostname"),
                        ],
                        "privateAddress": "10.96.0.1",
                        "needsRestart": false,
                    },
                }),
            ),
            sandbox(
                "work",
                json!({
                    "state": "sleeping",
                    "image": "ghcr.io/acme/tools:1",
                    "size": "large",
                    "reach": {
                        "requested": [port(3000, "tcp")],
                        "ports": [],
                        "address": null,
                        "pending": true,
                        "stale": true,
                    },
                }),
            ),
            sandbox(
                "scratch",
                json!({ "state": "failed", "detail": "ran out of memory" }),
            ),
        ]
    }

    pub(crate) fn catalog() -> CatalogDto {
        serde_json::from_value(json!({
            "images": [{ "key": "base", "label": "Base" }],
            "sizes": [{ "key": "small", "label": "Small" }, { "key": "large", "label": "Large" }],
            "defaultImage": "base",
            "defaultSize": "small",
            "defaultsWithdrawn": false,
            "maxSandboxes": 3,
            "ssh": { "host": "corral.example.com", "port": 48291 },
            "reach": { "offered": true, "ports": "any" },
            "public": { "offered": true },
        }))
        .unwrap()
    }

    pub(crate) fn loaded(sandboxes: Vec<SandboxDto>) -> Event {
        Event::Loaded(Ok(Box::new(Loaded {
            sandboxes,
            catalog: catalog(),
        })))
    }

    /// A console that loaded `sandboxes` at its first second.
    pub(crate) fn listing(sandboxes: Vec<SandboxDto>) -> Console {
        let mut console = Console::new();
        console.handle(Event::Seconds(0));
        console.handle(Event::Seconds(1));
        console.handle(loaded(sandboxes));
        console
    }

    fn keys(console: &mut Console, keys: &[Key]) -> Vec<Effect> {
        keys.iter()
            .filter_map(|&key| console.handle(Event::Key(key)))
            .collect()
    }

    fn names(console: &Console) -> Vec<String> {
        let names = console
            .sandboxes
            .iter()
            .map(|sandbox| sandbox.name.to_string());
        names.collect()
    }

    fn selected(console: &Console) -> Option<String> {
        console.selection().map(|sandbox| sandbox.name.to_string())
    }

    #[test]
    fn it_loads_at_once_then_five_seconds_after_each_load_ends_one_at_a_time() {
        let mut console = Console::new();
        assert_eq!(console.handle(Event::Seconds(0)), Some(Effect::Load));
        assert_eq!(console.handle(Event::Seconds(1)), None);
        assert_eq!(names(&console), Vec::<String>::new());
        console.handle(loaded(three()));
        assert_eq!(names(&console), ["main", "work", "scratch"]);
        assert_eq!(
            (console.refreshed, console.problem.as_deref()),
            (Some(1), None)
        );
        assert_eq!(console.handle(Event::Seconds(5)), None);
        assert_eq!(console.handle(Event::Seconds(6)), Some(Effect::Load));
        assert_eq!(console.handle(Event::Seconds(20)), None);
        console.handle(Event::Loaded(Err(UNREACHABLE.to_owned())));
        assert_eq!(names(&console), ["main", "work", "scratch"]);
        assert_eq!(
            (console.refreshed, console.problem.as_deref()),
            (Some(1), Some(UNREACHABLE))
        );
        assert_eq!(console.handle(Event::Seconds(24)), None);
        assert_eq!(console.handle(Event::Seconds(25)), Some(Effect::Load));
        console.handle(loaded(Vec::new()));
        assert_eq!(names(&console), Vec::<String>::new());
        assert_eq!(
            (console.refreshed, console.problem.as_deref()),
            (Some(25), None)
        );
    }

    #[test]
    fn the_list_moves_within_its_rows_and_keeps_the_sandbox_selected_across_a_refresh() {
        let mut console = listing(three());
        assert_eq!(selected(&console).as_deref(), Some("main"));
        assert_eq!(keys(&mut console, &[Key::Up]), []);
        assert_eq!(selected(&console).as_deref(), Some("main"));
        keys(&mut console, &[Key::Down, Key::Char('j'), Key::Down]);
        assert_eq!(selected(&console).as_deref(), Some("scratch"));
        keys(&mut console, &[Key::Char('k')]);
        assert_eq!(selected(&console).as_deref(), Some("work"));

        let mut reordered = three();
        reordered.reverse();
        console.handle(loaded(reordered));
        assert_eq!(selected(&console).as_deref(), Some("work"));
        let mut without_work = three();
        without_work.remove(1);
        console.handle(loaded(without_work));
        assert_eq!(selected(&console).as_deref(), Some("scratch"));
        console.handle(loaded(Vec::new()));
        assert_eq!(selected(&console), None);
        assert_eq!(
            keys(&mut console, &[Key::Down, Key::Up, Key::Char('n')]),
            []
        );
    }

    #[test]
    fn q_esc_ctrl_c_or_ctrl_d_leaves_and_other_keys_do_nothing() {
        for key in [Key::Char('q'), Key::Esc, Key::Interrupt, Key::End] {
            let mut console = listing(three());
            assert_eq!(
                keys(&mut console, &[Key::Char('x'), Key::Enter, Key::Tab]),
                []
            );
            assert_eq!(console.done(), None);
            assert_eq!(keys(&mut console, &[key]), [Effect::Leave], "{key:?}");
            assert_eq!(console.done(), Some(Outcome::Left));
        }
        let mut console = Console::new();
        assert_eq!(keys(&mut console, &[Key::Char('q')]), [Effect::Leave]);
    }

    #[test]
    fn a_failed_first_load_is_tried_again_and_shows_until_one_succeeds() {
        let mut console = Console::new();
        console.handle(Event::Seconds(0));
        console.handle(Event::Loaded(Err(UNREACHABLE.to_owned())));
        assert_eq!(
            (console.refreshed, console.problem.as_deref()),
            (None, Some(UNREACHABLE))
        );
        assert_eq!(console.handle(Event::Seconds(4)), None);
        assert_eq!(console.handle(Event::Seconds(5)), Some(Effect::Load));
        console.handle(loaded(three()));
        assert_eq!(
            (console.refreshed, console.problem.as_deref()),
            (Some(5), None)
        );
    }
}
