//! The console: a member's sandboxes and their setup on the terminal of a session that runs
//! `corral-console`, full screen or on lines, read and acted on through the public API as the
//! login's member.

mod lines;
mod run;
mod sandboxes;
mod setup;
mod words;

use std::sync::Arc;

use corral_api::dto::{CatalogDto, OfferedPorts, SandboxDto};
use corral_api::setup_dto::EntryDto;
use corral_core::app::CreateSandbox;
use corral_core::domain::{ImageKey, SandboxName, SizeKey};
use ratatui::Frame;
use russh::ChannelId;
use uuid::Uuid;

use self::run::ConsoleRun;
use self::setup::SetupScreen;
use crate::api::{ImageChoice, NamedImages, Offer, ReachOffer, SizeChoice};
use crate::link::Link;
use crate::lobby::installer::{self, Installer};
use crate::lobby::{self, Key, Passed, Program, Shown};
use crate::member::MemberClient;
use crate::relay::FromClient;
use crate::session::Terminal;

/// Seconds between the end of one load and the next.
const REFRESH: u64 = 5;
/// Seconds an action's outcome shows on the status line.
const SHOWN: u64 = 5;
/// The longest name the deletion's prompt takes, as a sandbox name's longest.
const MAX_NAME: usize = 32;

pub(crate) struct Console {
    handle: String,
    /// The web UI's base URL, where the member makes entries, presets and overrides.
    pub(crate) web: String,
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
    /// What the keys go to.
    pub(crate) mode: Mode,
    /// The one action under way.
    pub(crate) pending: Option<Pending>,
    /// What the last action did, or that one is still under way, and the second it said so.
    pub(crate) status: Option<(String, u64)>,
    /// The sentence that refused an action, beside the row it acted on until the next key.
    pub(crate) refusal: Option<(Action, String)>,
    /// The sandbox just made, selected once a load lists it.
    made: Option<SandboxName>,
    ended: Option<Outcome>,
}

/// Where loading the list is.
#[derive(Clone, Copy)]
enum Load {
    Due,
    /// Due again as soon as it ends, when an action changed the list meanwhile.
    Running {
        again: bool,
    },
    /// At this second.
    Ended(u64),
}

pub(crate) enum Mode {
    /// The sandboxes, which the keys move through and act on.
    List,
    /// The name asked for before a sandbox is deleted.
    Deleting(Deletion),
    /// The installer, making a sandbox.
    Creating(Box<Installer>),
    /// The entries, attached to and detached from one sandbox.
    Setup(SetupScreen),
}

pub(crate) struct Deletion {
    pub(crate) name: SandboxName,
    pub(crate) typed: String,
    /// Whether the name typed last is not the sandbox's.
    pub(crate) wrong: bool,
}

pub(crate) struct Pending {
    pub(crate) action: Action,
    /// The second it began.
    pub(crate) since: u64,
}

/// What the console does to one of the member's sandboxes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// Opens a shell in it on the console's session, waking it first.
    Enter(SandboxName),
    Wake(SandboxName),
    Sleep(SandboxName),
    Restart(SandboxName),
    MakeDefault(SandboxName),
    Delete(SandboxName),
    Create(CreateSandbox),
    Attach(Attachment),
    Detach(Attachment),
}

/// One of the member's entries on one of their sandboxes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Attachment {
    pub(crate) sandbox: SandboxName,
    pub(crate) id: Uuid,
    /// The variable's name or the file's path, as the console says it.
    pub(crate) entry: String,
}

/// An action, given the sandbox it acts on.
pub(crate) type OnSandbox = fn(SandboxName) -> Action;

impl Action {
    pub(crate) fn sandbox(&self) -> &SandboxName {
        match self {
            Self::Enter(name)
            | Self::Wake(name)
            | Self::Sleep(name)
            | Self::Restart(name)
            | Self::MakeDefault(name)
            | Self::Delete(name) => name,
            Self::Create(request) => &request.name,
            Self::Attach(on) | Self::Detach(on) => &on.sandbox,
        }
    }
}

/// How the console ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Left,
    /// Into a shell in this sandbox, on the same session.
    Enter(SandboxName),
    /// The member's session ended, and none could be minted again.
    SessionEnded,
}

pub(crate) enum Event {
    Key(Key),
    /// A line typed on lines.
    Answer(String),
    /// The sandboxes and the catalog, or why not.
    Loaded(Result<Box<Loaded>, String>),
    /// The action under way done, or the sentence that refuses it.
    Acted(Result<(), String>),
    /// Why no sandbox can be made from the image the installer names, if none can.
    ImageChecked(Option<String>),
    SessionEnded,
    /// Seconds since it opened.
    Seconds(u64),
}

pub(crate) struct Loaded {
    pub(crate) sandboxes: Vec<SandboxDto>,
    pub(crate) catalog: CatalogDto,
    /// The member's entries, for the Setup screen.
    pub(crate) entries: Option<Vec<EntryDto>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    Load,
    /// Loads the entries too.
    LoadSetup,
    Act(Action),
    CheckImage(String),
    Leave,
}

impl Console {
    pub(crate) fn new(handle: &str, web: &str) -> Self {
        Self {
            handle: handle.to_owned(),
            web: web.to_owned(),
            sandboxes: Vec::new(),
            catalog: None,
            selected: 0,
            now: 0,
            refreshed: None,
            load: Load::Due,
            problem: None,
            help: false,
            mode: Mode::List,
            pending: None,
            status: None,
            refusal: None,
            made: None,
            ended: None,
        }
    }

    pub(crate) fn selection(&self) -> Option<&SandboxDto> {
        self.sandboxes.get(self.selected)
    }

    pub(crate) fn handle(&mut self, event: Event) -> Option<Effect> {
        match event {
            Event::Key(key) => {
                self.refusal = None;
                self.key(key)
            }
            Event::Answer(answer) => {
                self.refusal = None;
                self.status = None;
                self.answer(answer.trim())
            }
            Event::Loaded(loaded) => {
                self.loaded(loaded);
                None
            }
            Event::Acted(acted) => self.acted(acted),
            Event::ImageChecked(problem) => self.install(installer::Event::ImageChecked(problem)),
            Event::SessionEnded => {
                self.ended = Some(Outcome::SessionEnded);
                None
            }
            Event::Seconds(seconds) => self.tick(seconds),
        }
    }

    /// Counts a second: of the installer's making while it makes a sandbox, and towards the
    /// next load.
    fn tick(&mut self, seconds: u64) -> Option<Effect> {
        self.now = seconds;
        if let (Mode::Creating(installer), Some(pending)) = (&mut self.mode, &self.pending) {
            let making = seconds.saturating_sub(pending.since);
            installer.handle(installer::Event::Seconds(making));
        }
        let due = match self.load {
            Load::Due => true,
            Load::Running { .. } => false,
            Load::Ended(at) => seconds >= at + REFRESH,
        };
        due.then(|| {
            self.load = Load::Running { again: false };
            self.screen_load()
        })
    }

    /// The load of the screen shown: the Setup screen's brings the entries too.
    fn screen_load(&self) -> Effect {
        match self.mode {
            Mode::Setup(_) => Effect::LoadSetup,
            Mode::List | Mode::Deleting(_) | Mode::Creating(_) => Effect::Load,
        }
    }

    fn key(&mut self, key: Key) -> Option<Effect> {
        match self.mode {
            Mode::Creating(_) => return self.install(installer::Event::Key(key)),
            Mode::Deleting(_) => return self.type_name(key),
            Mode::Setup(_) => return self.setup_key(key),
            Mode::List => {}
        }
        match key {
            Key::Esc | Key::Interrupt | Key::End | Key::Char('q') => Some(self.leave()),
            Key::Tab => self.open_setup(self.selection().map(|sandbox| sandbox.name.clone())),
            Key::Up | Key::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                None
            }
            Key::Down | Key::Char('j') => {
                self.selected = (self.selected + 1).min(self.sandboxes.len().saturating_sub(1));
                None
            }
            Key::Enter => self.act(Action::Enter),
            Key::Char('w') => self.act(Action::Wake),
            Key::Char('s') => self.act(Action::Sleep),
            Key::Char('r') => self.act(Action::Restart),
            Key::Char('*') => self.act(Action::MakeDefault),
            Key::Char('x') => self.ask_deletion(),
            Key::Char('n') => self.create(),
            _ => None,
        }
    }

    /// Takes a typed answer: a sandbox's number, alone or after `enter`, opens a shell in it;
    /// `w`, `s`, `r`, `*` or `x` and a number act on that one, and `setup` shows the setup on it
    /// or on the one selected; `n` makes one, `q` leaves, Enter alone lists the sandboxes again,
    /// and anything else says what can be typed.
    fn answer(&mut self, answer: &str) -> Option<Effect> {
        match self.mode {
            Mode::Creating(_) => return self.install(installer::Event::Answer(answer.to_owned())),
            Mode::Deleting(_) => return self.answer_name(answer),
            Mode::Setup(_) => {
                self.help = false;
                return self.answer_setup(answer);
            }
            Mode::List => {}
        }
        self.help = false;
        let parts: Vec<&str> = answer.split_whitespace().collect();
        match parts.as_slice() {
            [] => None,
            ["q"] => Some(self.leave()),
            ["n"] => self.create(),
            ["setup"] => self.open_setup(self.selection().map(|sandbox| sandbox.name.clone())),
            ["setup", number] => {
                self.pick(number)?;
                self.open_setup(self.selection().map(|sandbox| sandbox.name.clone()))
            }
            ["x", number] => {
                self.pick(number)?;
                self.ask_deletion()
            }
            [number] | ["enter", number] => self.act_on(number, Action::Enter),
            ["w", number] => self.act_on(number, Action::Wake),
            ["s", number] => self.act_on(number, Action::Sleep),
            ["r", number] => self.act_on(number, Action::Restart),
            ["*", number] => self.act_on(number, Action::MakeDefault),
            _ => {
                self.help = true;
                None
            }
        }
    }

    /// Selects the sandbox an answer numbers from 1, or says what can be typed.
    fn pick(&mut self, number: &str) -> Option<()> {
        match number.parse::<usize>() {
            Ok(n) if (1..=self.sandboxes.len()).contains(&n) => {
                self.selected = n - 1;
                Some(())
            }
            _ => {
                self.help = true;
                None
            }
        }
    }

    fn act_on(&mut self, number: &str, action: OnSandbox) -> Option<Effect> {
        self.pick(number)?;
        self.act(action)
    }

    /// Starts `action` on the selected sandbox, unless another is under way.
    fn act(&mut self, action: OnSandbox) -> Option<Effect> {
        let name = self.selection()?.name.clone();
        (!self.busy()).then(|| self.start(action(name)))
    }

    /// Whether an action is under way, which it then says.
    fn busy(&mut self) -> bool {
        let busy = self.pending.is_some();
        if busy {
            self.status = Some((words::STILL_WORKING.to_owned(), self.now));
        }
        busy
    }

    fn start(&mut self, action: Action) -> Effect {
        self.pending = Some(Pending {
            action: action.clone(),
            since: self.now,
        });
        Effect::Act(action)
    }

    /// Asks for the selected sandbox's name before deleting it.
    fn ask_deletion(&mut self) -> Option<Effect> {
        let name = self.selection()?.name.clone();
        if !self.busy() {
            self.mode = Mode::Deleting(Deletion {
                name,
                typed: String::new(),
                wrong: false,
            });
        }
        None
    }

    fn type_name(&mut self, key: Key) -> Option<Effect> {
        let Mode::Deleting(deletion) = &mut self.mode else {
            return None;
        };
        match key {
            Key::Esc | Key::Interrupt => self.mode = Mode::List,
            Key::Enter => return self.confirm(),
            Key::Char(c) if deletion.typed.chars().count() < MAX_NAME => {
                deletion.typed.push(c);
                deletion.wrong = false;
            }
            Key::Backspace => {
                deletion.typed.pop();
                deletion.wrong = false;
            }
            _ => {}
        }
        None
    }

    /// Takes a typed answer to the deletion's prompt, where nothing keeps the sandbox.
    fn answer_name(&mut self, answer: &str) -> Option<Effect> {
        let Mode::Deleting(deletion) = &mut self.mode else {
            return None;
        };
        if answer.is_empty() {
            self.mode = Mode::List;
            return None;
        }
        answer.clone_into(&mut deletion.typed);
        self.confirm()
    }

    /// Deletes the sandbox once its name is typed; the API is not asked before.
    fn confirm(&mut self) -> Option<Effect> {
        let Mode::Deleting(deletion) = &mut self.mode else {
            return None;
        };
        if deletion.typed.trim() != deletion.name.as_str() {
            deletion.wrong = true;
            return None;
        }
        let name = deletion.name.clone();
        self.mode = Mode::List;
        Some(self.start(Action::Delete(name)))
    }

    /// Opens the installer on what the catalog offers, once the catalog is loaded.
    fn create(&mut self) -> Option<Effect> {
        let offer = offer(self.catalog.as_ref()?, &self.handle);
        if !self.busy() {
            self.mode = Mode::Creating(Box::new(Installer::returning(offer)));
        }
        None
    }

    /// Hands `event` to the installer until it ends, doing what it asks the console's way: the
    /// API makes the sandbox, and the console comes back to its list.
    fn install(&mut self, event: installer::Event) -> Option<Effect> {
        let Mode::Creating(installer) = &mut self.mode else {
            return None;
        };
        let effect = installer.handle(event);
        if installer.done().is_some() {
            self.mode = Mode::List;
            return None;
        }
        let request = match effect? {
            installer::Effect::CheckImage(reference) => return Some(Effect::CheckImage(reference)),
            installer::Effect::Make(_) => request(installer),
            installer::Effect::Enter | installer::Effect::Leave => return None,
        };
        match request {
            Ok(request) => Some(self.start(Action::Create(request))),
            Err(error) => {
                installer.handle(installer::Event::Made(Err(error.to_string())));
                None
            }
        }
    }

    /// Takes how the action under way ended, and stops saying one is still under way.
    fn acted(&mut self, acted: Result<(), String>) -> Option<Effect> {
        let Pending { action, .. } = self.pending.take()?;
        self.status = None;
        let done = words::done(&action);
        match (action, acted) {
            (Action::Enter(name), Ok(())) => {
                self.ended = Some(Outcome::Enter(name));
                None
            }
            (Action::Create(request), acted) => {
                let made = acted.is_ok();
                self.install(installer::Event::Made(acted));
                if !made {
                    return None;
                }
                self.status = Some((done, self.now));
                self.made = Some(request.name);
                self.reload()
            }
            (_, Ok(())) => {
                self.status = Some((done, self.now));
                self.reload()
            }
            (action, Err(reason)) => {
                if self.shows_row_of(&action) {
                    self.refusal = Some((action, reason));
                } else {
                    self.status = Some((reason, self.now));
                }
                None
            }
        }
    }

    /// Whether the screen shown has the row `action` acted on, which its refusal goes beside.
    fn shows_row_of(&self, action: &Action) -> bool {
        let on_entry = matches!(action, Action::Attach(_) | Action::Detach(_));
        on_entry == matches!(self.mode, Mode::Setup(_))
    }

    /// Loads the list as soon as it can, after an action changed it.
    fn reload(&mut self) -> Option<Effect> {
        match &mut self.load {
            Load::Running { again } => {
                *again = true;
                None
            }
            Load::Due | Load::Ended(_) => {
                self.load = Load::Running { again: false };
                Some(self.screen_load())
            }
        }
    }

    /// Takes the list, selecting the sandbox just made once it is listed, and otherwise keeping
    /// the one selected where it still is.
    fn loaded(&mut self, loaded: Result<Box<Loaded>, String>) {
        self.load = match self.load {
            Load::Running { again: true } => Load::Due,
            _ => Load::Ended(self.now),
        };
        let Loaded {
            sandboxes,
            catalog,
            entries,
        } = match loaded {
            Ok(loaded) => *loaded,
            Err(reason) => {
                self.problem = Some(reason);
                return;
            }
        };
        if let Mode::Setup(setup) = &mut self.mode {
            setup.loaded(entries, &sandboxes);
        }
        let at = |name: &SandboxName| sandboxes.iter().position(|sandbox| &sandbox.name == name);
        let made = self.made.as_ref().and_then(&at);
        if made.is_some() {
            self.made = None;
        }
        let kept = made.or_else(|| self.selection().and_then(|sandbox| at(&sandbox.name)));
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

/// What the installer offers the member, from the catalog the API gives them: its images and
/// sizes, the images they may name and the reach they may ask for, with their defaults. It offers
/// no entries to choose, so a sandbox made from it gets those for new sandboxes.
pub(crate) fn offer(catalog: &CatalogDto, handle: &str) -> Offer {
    Offer {
        handle: handle.to_owned(),
        name: None,
        images: catalog
            .images
            .iter()
            .map(|image| ImageChoice {
                key: image.key.clone(),
                label: image.label.clone(),
            })
            .collect(),
        named_images: catalog.named_images.as_ref().map(|named| NamedImages {
            registries: named.registries.clone(),
            max_bytes: named.max_bytes,
        }),
        sizes: catalog
            .sizes
            .iter()
            .map(|size| SizeChoice {
                key: size.key.clone(),
                label: size.label.clone(),
                resources: None,
            })
            .collect(),
        default_image: catalog.default_image.to_string(),
        default_size: catalog.default_size.to_string(),
        entries: Vec::new(),
        reach: catalog.reach.offered.then(|| ReachOffer {
            ports: match &catalog.reach.ports {
                OfferedPorts::Any(_) => None,
                OfferedPorts::Only(ports) => Some(ports.iter().map(ToString::to_string).collect()),
            },
        }),
    }
}

/// What the API makes the installer's choices with.
fn request(installer: &Installer) -> corral_core::Result<CreateSandbox> {
    let offer = &installer.offer;
    let (image, image_reference) = match offer.images.get(installer.image) {
        Some(image) => (Some(ImageKey::parse(&image.key)?), None),
        None => (None, Some(installer.reference.trim().to_owned())),
    };
    let size = offer.sizes.get(installer.size);
    Ok(CreateSandbox {
        name: SandboxName::parse(&installer.name)?,
        image,
        image_reference,
        size: size.map(|size| SizeKey::parse(&size.key)).transpose()?,
        setup: None,
        repository: installer.repository(),
        reach: installer.reach(),
    })
}

impl Program for Console {
    type Event = Event;
    type Effect = Effect;
    type Outcome = Outcome;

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
        match &self.mode {
            Mode::Creating(installer) => installer.render(frame),
            Mode::Setup(setup) => setup::render(self, setup, frame),
            Mode::List | Mode::Deleting(_) => sandboxes::render(self, frame),
        }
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
        self.ended.clone()
    }
}

/// Runs the console on the session's terminal, or on lines without one, until the person
/// leaves or enters a sandbox.
pub(crate) async fn open(
    link: &Arc<Link>,
    id: ChannelId,
    terminal: &mut Terminal,
    env: &[(String, String)],
    from_client: &mut FromClient,
) -> Passed {
    let client = match MemberClient::open(link.server().clone(), &link.username).await {
        Ok(client) => client,
        Err(error) => return Passed::Refused(run::said(error)),
    };
    let mut console = Console::new(link.handle(), &client.web);
    let runner = ConsoleRun::new(client, link.clone());
    match lobby::on_terminal(&mut console, &runner, link, id, terminal, env, from_client).await {
        None => Passed::Gone,
        Some(Outcome::Left) => Passed::Left,
        Some(Outcome::Enter(name)) => Passed::Reached(runner.entered(&name)),
        Some(Outcome::SessionEnded) => Passed::Refused(words::SESSION_ENDED.to_owned()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use corral_api::dto::{CatalogDto, SandboxDto};
    use corral_api::setup_dto::EntryDto;
    use corral_core::app::CreateSandbox;
    use corral_core::domain::{ImageKey, Port, ReachRequest, Repository, SizeKey};
    use corral_core::fakes::sandbox_name;
    use serde_json::{Value, json};

    use super::{Action, Console, Effect, Event, Loaded, OnSandbox, Outcome, offer, run};
    use crate::api::{ImageChoice, NamedImages, Offer, ReachOffer, SizeChoice};
    use crate::lobby::{Key, Program, drawn_at};
    use crate::member;

    pub(crate) const UNREACHABLE: &str =
        "Corral cannot be reached right now; try again in a moment";

    pub(crate) const REFUSED: &str = "conflict: a session holds work awake";

    pub(crate) const WEB: &str = "https://corral.example.com";

    pub(crate) fn port(number: u16, protocol: &str) -> Value {
        json!({ "number": number, "protocol": protocol })
    }

    /// `written` with what `more` sets.
    fn with(mut written: Value, more: Value) -> Value {
        let Value::Object(more) = more else {
            panic!("not fields: {more}");
        };
        for (field, value) in more {
            written[field] = value;
        }
        written
    }

    /// A sandbox of adam's as the API lists it, with what `more` sets.
    pub(crate) fn sandbox(name: &str, more: Value) -> SandboxDto {
        let written = json!({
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
        serde_json::from_value(with(written, more)).unwrap()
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

    /// The catalog as the API gives it adam, with what `more` sets.
    fn catalog_with(more: Value) -> CatalogDto {
        let written = json!({
            "images": [{ "key": "base", "label": "Base" }],
            "sizes": [{ "key": "small", "label": "Small" }, { "key": "large", "label": "Large" }],
            "defaultImage": "base",
            "defaultSize": "small",
            "defaultsWithdrawn": false,
            "maxSandboxes": 3,
            "ssh": { "host": "corral.example.com", "port": 48291 },
            "reach": { "offered": true, "ports": "any" },
            "public": { "offered": true },
        });
        serde_json::from_value(with(written, more)).unwrap()
    }

    pub(crate) fn catalog() -> CatalogDto {
        catalog_with(json!({}))
    }

    pub(crate) fn loaded(sandboxes: Vec<SandboxDto>) -> Event {
        Event::Loaded(Ok(Box::new(Loaded {
            sandboxes,
            catalog: catalog(),
            entries: None,
        })))
    }

    /// A console that loaded `sandboxes` at its first second.
    pub(crate) fn listing(sandboxes: Vec<SandboxDto>) -> Console {
        let mut console = Console::new("adam", WEB);
        console.handle(Event::Seconds(0));
        console.handle(Event::Seconds(1));
        console.handle(loaded(sandboxes));
        console
    }

    /// The id of the entry numbered `n`.
    pub(crate) fn entry_id(n: u8) -> uuid::Uuid {
        format!("00000000-0000-4000-8000-0000000000{n:02}")
            .parse()
            .unwrap()
    }

    /// One of adam's entries as the API lists it, numbered `n`, with what `more` sets.
    pub(crate) fn entry(n: u8, kind: &str, target: &str, more: Value) -> EntryDto {
        let written = json!({
            "id": entry_id(n),
            "kind": kind,
            "target": target,
            "secret": false,
            "template": false,
            "executable": false,
            "applyToNew": false,
            "value": {
                "setAt": "2026-12-01T10:00:00Z",
                "size": 13,
                "shown": "text",
                "text": "a-plain-value",
            },
            "createdAt": "2026-12-01T10:00:00Z",
            "references": [],
            "shared": null,
            "sandboxes": [],
            "duplicate": false,
            "shadows": false,
            "shadowed": false,
        });
        serde_json::from_value(with(written, more)).unwrap()
    }

    /// Attached to `names`, with no value of theirs.
    fn on(names: &[&str]) -> Value {
        let on = names
            .iter()
            .map(|name| json!({ "sandbox": name, "overridden": false, "unresolved": [] }));
        on.collect()
    }

    /// The values in `entries()`, none of which the console shows.
    pub(crate) const VALUES: [&str; 3] = ["a-plain-value", "vim-plain-value", "sk-a"];

    /// Adam's setup as the API lists it, the admin's then his own, each by target: the admin
    /// requires `GATEWAY_URL` and offers `OPENAI_BASE_URL`, attached to `work`, in place of which
    /// adam has his own, attached to `main` with a value of its own there; adam's LLM key and git
    /// files, which presets write, and two more of his own.
    pub(crate) fn entries() -> Vec<EntryDto> {
        let at = "2026-12-01T10:00:00Z";
        let masked = json!({
            "setAt": at, "size": 23, "shown": "masked", "length": 23, "head": "sk-a", "tail": "ef",
        });
        let hidden = json!({ "setAt": at, "size": 41, "shown": "hidden" });
        let editor = json!({ "setAt": at, "size": 15, "shown": "text", "text": "vim-plain-value" });
        let overridden = json!([{ "sandbox": "main", "overridden": true, "unresolved": [] }]);
        vec![
            entry(
                1,
                "variable",
                "GATEWAY_URL",
                json!({ "shared": "required", "sandboxes": on(&["main", "scratch", "work"]) }),
            ),
            entry(
                2,
                "variable",
                "OPENAI_BASE_URL",
                json!({ "shared": "offered", "shadowed": true, "sandboxes": on(&["work"]) }),
            ),
            entry(
                3,
                "file",
                ".config/tool.toml",
                json!({ "template": true, "sandboxes": on(&["main"]) }),
            ),
            entry(
                4,
                "file",
                ".git-credentials",
                json!({ "secret": true, "value": hidden, "sandboxes": on(&["main"]) }),
            ),
            entry(5, "file", ".gitconfig", json!({})),
            entry(
                6,
                "variable",
                "ANTHROPIC_API_KEY",
                json!({ "secret": true, "value": masked, "sandboxes": on(&["main", "work"]) }),
            ),
            entry(7, "variable", "EDITOR", json!({ "value": editor })),
            entry(
                8,
                "variable",
                "OPENAI_BASE_URL",
                json!({ "shadows": true, "sandboxes": overridden }),
            ),
        ]
    }

    /// The sandboxes, the catalog and `entries`, as the Setup screen loads them.
    pub(crate) fn loaded_setup(sandboxes: Vec<SandboxDto>, entries: Vec<EntryDto>) -> Event {
        Event::Loaded(Ok(Box::new(Loaded {
            sandboxes,
            catalog: catalog(),
            entries: Some(entries),
        })))
    }

    /// A console that listed `three()`, then showed adam's setup on `main` once Tab asked.
    pub(crate) fn setting_up() -> Console {
        let mut console = listing(three());
        assert_eq!(
            console.handle(Event::Key(Key::Tab)),
            Some(Effect::LoadSetup)
        );
        console.handle(loaded_setup(three(), entries()));
        console
    }

    fn keys(console: &mut Console, keys: &[Key]) -> Vec<Effect> {
        keys.iter()
            .filter_map(|&key| console.handle(Event::Key(key)))
            .collect()
    }

    fn typed(text: &str) -> Vec<Key> {
        text.chars().map(Key::Char).collect()
    }

    pub(crate) fn act(name: &str, action: OnSandbox) -> Effect {
        Effect::Act(action(sandbox_name(name)))
    }

    fn screen(console: &Console) -> String {
        drawn_at(console, 80, 24)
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
        let mut console = Console::new("adam", WEB);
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
            keys(
                &mut console,
                &[Key::Down, Key::Up, Key::Enter, Key::Char('s')]
            ),
            []
        );
    }

    #[test]
    fn q_esc_ctrl_c_or_ctrl_d_leaves_and_other_keys_do_nothing() {
        for key in [Key::Char('q'), Key::Esc, Key::Interrupt, Key::End] {
            let mut console = listing(three());
            assert_eq!(
                keys(&mut console, &[Key::Char('z'), Key::Char(' '), Key::Right]),
                []
            );
            assert_eq!(console.done(), None);
            assert_eq!(keys(&mut console, &[key]), [Effect::Leave], "{key:?}");
            assert_eq!(console.done(), Some(Outcome::Left));
        }
        let mut console = Console::new("adam", WEB);
        assert_eq!(keys(&mut console, &[Key::Char('q')]), [Effect::Leave]);
    }

    #[test]
    fn a_failed_first_load_is_tried_again_and_shows_until_one_succeeds() {
        let mut console = Console::new("adam", WEB);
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

    #[test]
    fn each_key_acts_on_the_selected_sandbox_and_what_it_did_shows_five_seconds() {
        let cases: [(char, OnSandbox, &str); 4] = [
            ('w', Action::Wake, "work is waking."),
            ('s', Action::Sleep, "work is going to sleep."),
            ('r', Action::Restart, "work is restarting."),
            ('*', Action::MakeDefault, "work is now the default."),
        ];
        for (key, action, said) in cases {
            let mut console = listing(three());
            keys(&mut console, &[Key::Down]);
            let acted = keys(&mut console, &[Key::Char(key)]);
            assert_eq!(acted, [act("work", action)], "{key}");
            console.handle(Event::Seconds(3));
            assert!(!screen(&console).contains(said), "{key}");
            let reloaded = console.handle(Event::Acted(Ok(())));
            assert_eq!(reloaded, Some(Effect::Load), "{key}");
            assert!(screen(&console).contains(said), "{key}");
            console.handle(Event::Seconds(7));
            assert!(screen(&console).contains(said), "{key}");
            console.handle(Event::Seconds(8));
            assert!(!screen(&console).contains(said), "{key}");
        }
    }

    #[test]
    fn one_action_runs_at_a_time_and_another_key_says_one_is_still_under_way() {
        let mut console = listing(three());
        assert_eq!(
            keys(&mut console, &[Key::Char('s')]),
            [act("main", Action::Sleep)]
        );
        let others = [
            Key::Char('w'),
            Key::Enter,
            Key::Char('r'),
            Key::Char('*'),
            Key::Char('x'),
            Key::Char('n'),
        ];
        assert_eq!(keys(&mut console, &others), []);
        assert!(screen(&console).contains("Still working..."));
        keys(&mut console, &[Key::Down]);
        assert_eq!(selected(&console).as_deref(), Some("work"));
        console.handle(Event::Acted(Ok(())));
        assert!(screen(&console).contains("main is going to sleep."));
        assert_eq!(
            keys(&mut console, &[Key::Char('w')]),
            [act("work", Action::Wake)]
        );
    }

    #[test]
    fn a_refusal_shows_beside_its_row_until_the_next_key() {
        let mut console = listing(three());
        keys(&mut console, &[Key::Down, Key::Char('s')]);
        assert_eq!(console.handle(Event::Acted(Err(REFUSED.to_owned()))), None);
        let shown = screen(&console);
        let lines: Vec<&str> = shown.lines().collect();
        let row = lines
            .iter()
            .position(|line| line.contains("> work"))
            .unwrap();
        assert!(lines[row + 1].contains(REFUSED), "{shown}");
        assert!(!shown.contains("work is going to sleep."), "{shown}");
        keys(&mut console, &[Key::Up]);
        assert!(!screen(&console).contains(REFUSED));
    }

    #[test]
    fn an_action_corral_does_not_answer_in_time_says_so_and_another_may_start() {
        let mut console = listing(three());
        keys(&mut console, &[Key::Char('s')]);
        let timed_out = run::said(member::Error::TimedOut);
        assert_eq!(console.handle(Event::Acted(Err(timed_out))), None);
        let shown = screen(&console);
        assert!(shown.contains("Corral did not answer in time."), "{shown}");
        assert_eq!(
            keys(&mut console, &[Key::Char('w')]),
            [act("main", Action::Wake)]
        );
    }

    #[test]
    fn enter_opens_a_shell_in_the_selected_sandbox_counting_the_seconds_it_wakes() {
        let mut console = listing(three());
        keys(&mut console, &[Key::Down]);
        assert_eq!(
            keys(&mut console, &[Key::Enter]),
            [act("work", Action::Enter)]
        );
        console.handle(Event::Seconds(1));
        assert!(!screen(&console).contains("Waking work"));
        console.handle(Event::Seconds(13));
        assert!(screen(&console).contains("Waking work... 12 s"));
        let refused = "cannot wake sandbox work: one sandbox runs at a time";
        console.handle(Event::Acted(Err(refused.to_owned())));
        assert_eq!(console.done(), None);
        let shown = screen(&console);
        assert!(shown.contains(refused), "{shown}");
        assert!(!shown.contains("Waking work"), "{shown}");
        assert_eq!(
            keys(&mut console, &[Key::Enter]),
            [act("work", Action::Enter)]
        );
        console.handle(Event::Acted(Ok(())));
        assert_eq!(console.done(), Some(Outcome::Enter(sandbox_name("work"))));
    }

    #[test]
    fn x_asks_for_the_typed_name_and_refuses_another_before_the_api_is_asked() {
        let mut console = listing(three());
        keys(&mut console, &[Key::Down, Key::Down]);
        assert_eq!(keys(&mut console, &[Key::Char('x')]), []);
        let rule = "Type scratch to delete it, or press Esc to keep it:";
        assert!(screen(&console).contains(rule));
        assert_eq!(keys(&mut console, &typed("scratc")), []);
        assert_eq!(keys(&mut console, &[Key::Enter]), []);
        assert!(screen(&console).contains("Problem: that is not scratch"));
        keys(&mut console, &typed("h"));
        assert!(!screen(&console).contains("Problem:"));
        assert_eq!(
            keys(&mut console, &[Key::Enter]),
            [act("scratch", Action::Delete)]
        );
        console.handle(Event::Acted(Ok(())));
        assert!(screen(&console).contains("scratch is being deleted."));

        let mut console = listing(three());
        keys(&mut console, &[Key::Char('x')]);
        assert_eq!(keys(&mut console, &typed("q")), []);
        assert_eq!(keys(&mut console, &[Key::Esc]), []);
        assert!(!screen(&console).contains("to delete it"));
        assert_eq!(keys(&mut console, &[Key::Char('q')]), [Effect::Leave]);
    }

    #[test]
    fn n_runs_the_installer_on_the_catalog_then_selects_the_sandbox_made() {
        let mut console = listing(three());
        assert_eq!(keys(&mut console, &[Key::Char('n')]), []);
        assert!(screen(&console).contains("Name the new sandbox (a-z, 0-9 and -, up to 32):"));
        keys(&mut console, &typed("fresh"));
        let to_summary = [
            Key::Enter,
            Key::Enter,
            Key::Down,
            Key::Enter,
            Key::Enter,
            Key::Enter,
        ];
        assert_eq!(keys(&mut console, &to_summary), []);
        let shown = screen(&console);
        assert!(shown.contains("Size         Large (large)"), "{shown}");
        let request = CreateSandbox {
            name: sandbox_name("fresh"),
            image: Some(ImageKey::parse("base").unwrap()),
            image_reference: None,
            size: Some(SizeKey::parse("large").unwrap()),
            setup: None,
            repository: None,
            reach: None,
        };
        assert_eq!(
            keys(&mut console, &[Key::Enter]),
            [Effect::Act(Action::Create(request))]
        );
        console.handle(Event::Seconds(4));
        let shown = screen(&console);
        assert!(shown.contains("Creating fresh.adam... 3 s"), "{shown}");
        assert!(!shown.contains("Its shell opens here"), "{shown}");
        assert_eq!(keys(&mut console, &[Key::Esc, Key::Char('q')]), []);

        assert_eq!(console.handle(Event::Acted(Ok(()))), Some(Effect::Load));
        let shown = screen(&console);
        assert!(shown.contains("fresh is made."), "{shown}");
        assert!(shown.contains("> main     running"), "{shown}");
        console.handle(loaded(three()));
        assert_eq!(selected(&console).as_deref(), Some("main"));
        let with_fresh = || {
            let mut four = three();
            four.push(sandbox("fresh", json!({ "size": "large" })));
            four
        };
        console.handle(loaded(with_fresh()));
        assert_eq!(selected(&console).as_deref(), Some("fresh"));
        keys(&mut console, &[Key::Up]);
        console.handle(loaded(with_fresh()));
        assert_eq!(selected(&console).as_deref(), Some("scratch"));
    }

    #[test]
    fn a_refused_creation_shows_in_the_installer_and_esc_goes_back_to_the_list() {
        let mut console = listing(three());
        keys(&mut console, &[Key::Char('n')]);
        keys(&mut console, &typed("fresh"));
        assert_eq!(keys(&mut console, &[Key::Enter; 6]).len(), 1);
        let refused = "cannot make sandbox fresh: at most 3 sandboxes per member";
        assert_eq!(console.handle(Event::Acted(Err(refused.to_owned()))), None);
        let shown = screen(&console);
        assert!(shown.contains("Could not create fresh.adam:"), "{shown}");
        assert!(shown.contains(refused), "{shown}");
        keys(&mut console, &[Key::Enter]);
        assert!(screen(&console).contains("Create it?"));
        assert_eq!(keys(&mut console, &[Key::Esc]), []);
        assert!(screen(&console).contains("> main     running"));
        assert_eq!(console.done(), None);
        assert_eq!(keys(&mut console, &[Key::Char('q')]), [Effect::Leave]);
    }

    #[test]
    fn another_image_is_checked_and_the_request_carries_every_choice() {
        let named = catalog_with(json!({
            "namedImages": { "registries": ["ghcr.io/acme"], "maxBytes": 524_288_000 },
        }));
        let mut console = Console::new("adam", WEB);
        console.handle(Event::Seconds(0));
        console.handle(Event::Loaded(Ok(Box::new(Loaded {
            sandboxes: three(),
            catalog: named,
            entries: None,
        }))));
        keys(&mut console, &[Key::Char('n')]);
        keys(&mut console, &typed("fresh"));
        keys(&mut console, &[Key::Enter, Key::Down, Key::Enter]);
        keys(&mut console, &typed("ghcr.io/acme/tools:1"));
        assert_eq!(
            keys(&mut console, &[Key::Enter]),
            [Effect::CheckImage("ghcr.io/acme/tools:1".to_owned())]
        );
        assert_eq!(console.handle(Event::ImageChecked(None)), None);
        assert!(screen(&console).contains("Choose the size:"));
        keys(&mut console, &[Key::Enter]);
        keys(
            &mut console,
            &typed("https://github.com/adamaq01/corral.git"),
        );
        keys(&mut console, &[Key::Enter]);
        keys(&mut console, &typed("main"));
        keys(&mut console, &[Key::Enter]);
        keys(&mut console, &typed("8080/tcp"));
        keys(&mut console, &[Key::Enter]);
        let request = CreateSandbox {
            name: sandbox_name("fresh"),
            image: None,
            image_reference: Some("ghcr.io/acme/tools:1".to_owned()),
            size: Some(SizeKey::parse("small").unwrap()),
            setup: None,
            repository: Some(
                Repository::new("https://github.com/adamaq01/corral.git", Some("main")).unwrap(),
            ),
            reach: Some(ReachRequest::new(vec![Port::parse("8080/tcp").unwrap()]).unwrap()),
        };
        let made = keys(&mut console, &[Key::Enter]);
        assert_eq!(made, [Effect::Act(Action::Create(request.clone()))]);
        let sent = serde_json::to_value(&request).unwrap();
        assert_eq!(
            serde_json::from_value::<CreateSandbox>(sent).unwrap(),
            request
        );
    }

    #[test]
    fn the_installer_is_offered_the_catalogs_images_sizes_and_reach() {
        let size = |key: &str, label: &str| SizeChoice {
            key: key.to_owned(),
            label: label.to_owned(),
            resources: None,
        };
        assert_eq!(
            offer(&catalog(), "adam"),
            Offer {
                handle: "adam".to_owned(),
                name: None,
                images: vec![ImageChoice {
                    key: "base".to_owned(),
                    label: "Base".to_owned(),
                }],
                named_images: None,
                sizes: vec![size("small", "Small"), size("large", "Large")],
                default_image: "base".to_owned(),
                default_size: "small".to_owned(),
                entries: Vec::new(),
                reach: Some(ReachOffer { ports: None }),
            }
        );
        let narrowed = catalog_with(json!({
            "namedImages": { "registries": ["ghcr.io/acme"], "maxBytes": 524_288_000 },
            "reach": { "offered": true, "ports": [port(8080, "tcp")] },
        }));
        let offered = offer(&narrowed, "adam");
        assert_eq!(
            offered.named_images,
            Some(NamedImages {
                registries: vec!["ghcr.io/acme".to_owned()],
                max_bytes: 500 << 20,
            })
        );
        assert_eq!(
            offered.reach,
            Some(ReachOffer {
                ports: Some(vec!["8080/tcp".to_owned()]),
            })
        );
        let closed = catalog_with(json!({ "reach": { "offered": false, "ports": "any" } }));
        assert_eq!(offer(&closed, "adam").reach, None);
    }

    #[test]
    fn an_ended_session_ends_the_console() {
        let mut console = listing(three());
        keys(&mut console, &[Key::Char('s')]);
        assert_eq!(console.handle(Event::SessionEnded), None);
        assert_eq!(console.done(), Some(Outcome::SessionEnded));
    }
}
