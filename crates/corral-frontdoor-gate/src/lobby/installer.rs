//! The lobby's choices and the steps through them, whichever way the terminal shows them: keys
//! on a full screen, or answers typed on a line; and the runner of what they ask of Corral.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use corral_core::Error;
use corral_core::domain::{Port, ReachRequest, Repository, SandboxName};
use ratatui::Frame;
use tracing::{info, warn};

use super::keys::Key;
use super::lines::{self, Shown};
use super::program::{Outcome, Program, Run, Running};
use super::screen;
use crate::api::{Create, Created, Offer, OfferedEntry, ReachSpec, RepositorySpec, Spec};
use crate::bridge::Bridge;
use crate::link::{Link, unreachable};

const MAX_NAME: usize = 32;
const MAX_REFERENCE: usize = 512;
const MAX_URL: usize = 1024;
const MAX_BRANCH: usize = 255;
const MAX_PORTS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// The login named only its user, who has no sandbox yet.
    Name,
    Image,
    /// An image of the person's own naming, in place of the catalog's.
    Reference,
    Size,
    Setup,
    /// A repository to clone at the first start: its URL, then, given one, its branch.
    Repository(Field),
    /// The ports to reach the sandbox on from the home network, where this Corral offers reach.
    Reach,
    Summary,
    Making(Phase),
    /// Making refused, for this reason: nothing was made.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Field {
    Url,
    Branch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Creating,
    Starting,
}

/// Where the installer goes once the sandbox is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Then {
    /// Into its shell, on the connection that made it.
    Enter,
    /// Back to the console's list.
    Return,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Key(Key),
    /// A line typed in answer to the step's question.
    Answer(String),
    /// Why the image reference cannot be used, if it cannot.
    ImageChecked(Option<String>),
    /// Made, or why not.
    Made(Result<(), String>),
    /// Into the sandbox made, or refused it.
    Entered,
    /// Seconds into the phase of making.
    Seconds(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    CheckImage(String),
    Make(Create),
    /// The connection goes into the sandbox made, waking it.
    Enter,
    /// The person leaves, with nothing made.
    Leave,
}

pub(crate) struct Installer {
    pub(crate) offer: Offer,
    pub(crate) step: Step,
    pub(crate) name: String,
    /// The image picked: one of the catalog's, or at its length "Another image".
    pub(crate) image: usize,
    pub(crate) reference: String,
    pub(crate) size: usize,
    /// For each entry, whether it is chosen: always, for a required one.
    pub(crate) chosen: Vec<bool>,
    /// The entry the cursor is on.
    pub(crate) entry: usize,
    pub(crate) url: String,
    pub(crate) branch: String,
    /// The ports to reach it on, as typed.
    pub(crate) ports: String,
    /// What is wrong with the last answer, shown with its step.
    pub(crate) problem: Option<String>,
    pub(crate) checking: bool,
    pub(crate) seconds: u64,
    pub(crate) then: Then,
    ended: Option<Outcome>,
}

impl Installer {
    /// Starts from the owner's defaults, with the entries for new sandboxes chosen and the
    /// required ones first.
    pub(crate) fn new(mut offer: Offer) -> Self {
        offer.entries.sort_by_key(|entry| !entry.required());
        let image = offer
            .images
            .iter()
            .position(|image| image.key == offer.default_image)
            .unwrap_or(0);
        let size = offer
            .sizes
            .iter()
            .position(|size| size.key == offer.default_size)
            .unwrap_or(0);
        let chosen = offer
            .entries
            .iter()
            .map(|entry| entry.required() || entry.apply_to_new)
            .collect();
        let entry = offer
            .entries
            .iter()
            .position(|entry| !entry.required())
            .unwrap_or(0);
        Self {
            step: if offer.name.is_some() {
                Step::Image
            } else {
                Step::Name
            },
            name: offer.name.clone().unwrap_or_default(),
            image,
            reference: String::new(),
            size,
            chosen,
            entry,
            url: String::new(),
            branch: String::new(),
            ports: String::new(),
            problem: None,
            checking: false,
            seconds: 0,
            then: Then::Enter,
            ended: None,
            offer,
        }
    }

    /// As `new`, for the console, which it goes back to once the sandbox is made.
    pub(crate) fn returning(offer: Offer) -> Self {
        Self {
            then: Then::Return,
            ..Self::new(offer)
        }
    }

    /// The login of the sandbox being made, as `<name>.<handle>`.
    pub(crate) fn login(&self) -> String {
        format!("{}.{}", self.name, self.offer.handle)
    }

    /// The images to pick from: the catalog's, then "Another image" where users may name one.
    pub(crate) fn image_count(&self) -> usize {
        self.offer.images.len() + usize::from(self.offer.named_images.is_some())
    }

    pub(crate) fn another_image(&self) -> bool {
        self.image == self.offer.images.len()
    }

    /// The image as a summary and a spec name it: a catalog key, or the reference.
    pub(crate) fn image_spec(&self) -> String {
        match self.offer.images.get(self.image) {
            Some(image) => image.key.clone(),
            None => self.reference.trim().to_owned(),
        }
    }

    /// The entries the sandbox gets.
    pub(crate) fn chosen_entries(&self) -> impl Iterator<Item = &OfferedEntry> {
        self.offer
            .entries
            .iter()
            .enumerate()
            .filter_map(|(at, entry)| self.gets(at).then_some(entry))
    }

    /// Whether the sandbox gets the entry at `at`: chosen, and not set aside.
    pub(crate) fn gets(&self, at: usize) -> bool {
        self.chosen[at] && self.replaced_by(at).is_none()
    }

    /// The owner's chosen entry that sets aside the offered entry at `at`, which then can be
    /// neither chosen nor attached.
    pub(crate) fn replaced_by(&self, at: usize) -> Option<&OfferedEntry> {
        let offered = &self.offer.entries[at];
        if !offered.shadowed {
            return None;
        }
        self.offer
            .entries
            .iter()
            .zip(&self.chosen)
            .find(|&(own, &chosen)| chosen && own.shared.is_none() && own.collides(offered))
            .map(|(own, _)| own)
    }

    /// The entries the person may leave out, with their place among all the entries.
    pub(crate) fn toggles(&self) -> impl Iterator<Item = (usize, &OfferedEntry)> {
        self.offer
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !entry.required())
    }

    /// The repository to clone, unless the URL is left empty.
    pub(crate) fn repository(&self) -> Option<Repository> {
        self.typed_repository().and_then(Result::ok)
    }

    /// The repository the URL and branch typed make, the repository's default branch for an
    /// empty one, unless the URL is left empty.
    fn typed_repository(&self) -> Option<corral_core::Result<Repository>> {
        let url = self.url.trim();
        let branch = Some(self.branch.trim()).filter(|branch| !branch.is_empty());
        (!url.is_empty()).then(|| Repository::new(url, branch))
    }

    /// The reach to ask for, unless no port is typed.
    pub(crate) fn reach(&self) -> Option<ReachRequest> {
        self.typed_reach().and_then(Result::ok)
    }

    /// The reach the ports typed between spaces or commas make, unless none is typed.
    fn typed_reach(&self) -> Option<corral_core::Result<ReachRequest>> {
        let typed: Vec<&str> = self
            .ports
            .split([' ', ','])
            .filter(|port| !port.is_empty())
            .collect();
        (!typed.is_empty()).then(|| {
            typed
                .into_iter()
                .map(Port::parse)
                .collect::<corral_core::Result<_>>()
                .and_then(ReachRequest::new)
        })
    }

    /// The steps this lobby goes through, for a guide to where the person is.
    pub(crate) fn steps(&self) -> Vec<Step> {
        let mut steps = Vec::new();
        if self.offer.name.is_none() {
            steps.push(Step::Name);
        }
        steps.push(Step::Image);
        if self.another_image() {
            steps.push(Step::Reference);
        }
        steps.push(Step::Size);
        if !self.offer.entries.is_empty() {
            steps.push(Step::Setup);
        }
        steps.push(Step::Repository(Field::Url));
        if self.offer.reach.is_some() {
            steps.push(Step::Reach);
        }
        steps.push(Step::Summary);
        steps
    }

    pub(crate) fn handle(&mut self, event: Event) -> Option<Effect> {
        match event {
            Event::Key(key) => self.key(key),
            Event::Answer(answer) => self.answer(answer.trim()),
            Event::ImageChecked(problem) => {
                self.checking = false;
                self.problem = problem;
                if self.problem.is_none() && self.step == Step::Reference {
                    self.step = Step::Size;
                }
                None
            }
            Event::Made(Ok(())) => match self.then {
                Then::Enter => {
                    self.step = Step::Making(Phase::Starting);
                    self.seconds = 0;
                    Some(Effect::Enter)
                }
                Then::Return => {
                    self.ended = Some(Outcome::Made);
                    None
                }
            },
            Event::Made(Err(reason)) => {
                self.step = Step::Failed(reason);
                None
            }
            Event::Entered => {
                self.ended = Some(Outcome::Made);
                None
            }
            Event::Seconds(seconds) => {
                self.seconds = seconds;
                None
            }
        }
    }

    fn key(&mut self, key: Key) -> Option<Effect> {
        if matches!(self.step, Step::Making(_)) {
            return None;
        }
        if matches!(key, Key::Esc | Key::Interrupt) {
            return Some(self.leave());
        }
        if self.checking {
            return None;
        }
        match (&self.step, key) {
            (Step::Name, key) => {
                if self.edit(key, MAX_NAME, |installer| &mut installer.name) {
                    return None;
                }
                match key {
                    Key::Enter => self.submit_name(),
                    _ => None,
                }
            }
            (Step::Reference | Step::Repository(_) | Step::Reach, Key::Up) => {
                self.back();
                None
            }
            (Step::Reference, key) => {
                if self.edit(key, MAX_REFERENCE, |installer| &mut installer.reference) {
                    return None;
                }
                match key {
                    Key::Enter => self.submit_reference(),
                    _ => None,
                }
            }
            (Step::Repository(field), key) => {
                let field = *field;
                let max = match field {
                    Field::Url => MAX_URL,
                    Field::Branch => MAX_BRANCH,
                };
                if self.edit(key, max, |installer| installer.field(field)) {
                    return None;
                }
                match key {
                    Key::Enter => self.submit_repository(field),
                    _ => None,
                }
            }
            (Step::Reach, key) => {
                if self.edit(key, MAX_PORTS, |installer| &mut installer.ports) {
                    return None;
                }
                match key {
                    Key::Enter => self.submit_reach(),
                    _ => None,
                }
            }
            (Step::Failed(_), Key::Enter | Key::Left | Key::Backspace) => {
                self.step = Step::Summary;
                None
            }
            (_, Key::Char('q') | Key::End) => Some(self.leave()),
            (_, Key::Up | Key::Char('k')) => {
                self.move_cursor(false);
                None
            }
            (_, Key::Down | Key::Char('j') | Key::Tab) => {
                self.move_cursor(true);
                None
            }
            (Step::Setup, Key::Char(' ' | 'x')) => {
                if let Some(entry) = self.offer.entries.get(self.entry)
                    && !entry.required()
                    && self.replaced_by(self.entry).is_none()
                {
                    self.chosen[self.entry] = !self.chosen[self.entry];
                }
                None
            }
            (_, Key::Left | Key::Backspace) => {
                self.back();
                None
            }
            (_, Key::Enter | Key::Right) => self.next(),
            _ => None,
        }
    }

    fn leave(&mut self) -> Effect {
        self.ended = Some(Outcome::Left);
        Effect::Leave
    }

    /// Types `key` into a text field, saying whether it was a key that edits.
    fn edit(&mut self, key: Key, max: usize, field: impl Fn(&mut Self) -> &mut String) -> bool {
        match key {
            Key::Char(c) => {
                let text = field(self);
                if text.chars().count() < max {
                    text.push(c);
                }
            }
            Key::Backspace => {
                field(self).pop();
            }
            _ => return false,
        }
        self.problem = None;
        true
    }

    fn move_cursor(&mut self, down: bool) {
        let (cursor, count) = match self.step {
            Step::Image => (&mut self.image, self.offer.images.len()),
            Step::Size => (&mut self.size, self.offer.sizes.len()),
            Step::Setup => (&mut self.entry, self.offer.entries.len()),
            _ => return,
        };
        let count = if self.step == Step::Image {
            count + usize::from(self.offer.named_images.is_some())
        } else {
            count
        };
        if down {
            *cursor = (*cursor + 1).min(count.saturating_sub(1));
        } else {
            *cursor = cursor.saturating_sub(1);
        }
    }

    fn next(&mut self) -> Option<Effect> {
        self.problem = None;
        self.step = match self.step {
            Step::Image if self.another_image() => Step::Reference,
            Step::Image => Step::Size,
            Step::Size if self.offer.entries.is_empty() => Step::Repository(Field::Url),
            Step::Size => Step::Setup,
            Step::Setup => Step::Repository(Field::Url),
            Step::Summary => return Some(self.make()),
            _ => return None,
        };
        None
    }

    fn back(&mut self) {
        self.problem = None;
        self.step = match self.step {
            Step::Image if self.offer.name.is_none() => Step::Name,
            Step::Size if self.another_image() => Step::Reference,
            Step::Reference | Step::Size => Step::Image,
            Step::Setup => Step::Size,
            Step::Repository(Field::Url) if self.offer.entries.is_empty() => Step::Size,
            Step::Repository(Field::Url) => Step::Setup,
            Step::Repository(Field::Branch) => Step::Repository(Field::Url),
            Step::Summary if self.offer.reach.is_some() => Step::Reach,
            Step::Reach | Step::Summary if self.url.trim().is_empty() => {
                Step::Repository(Field::Url)
            }
            Step::Reach | Step::Summary => Step::Repository(Field::Branch),
            ref step => step.clone(),
        };
    }

    fn submit_name(&mut self) -> Option<Effect> {
        match SandboxName::parse(self.name.trim()) {
            Ok(name) => {
                self.name = name.to_string();
                self.problem = None;
                self.step = Step::Image;
            }
            Err(Error::Invalid(why)) => self.problem = Some(why),
            Err(error) => self.problem = Some(error.to_string()),
        }
        None
    }

    fn submit_reference(&mut self) -> Option<Effect> {
        let reference = self.reference.trim();
        if reference.is_empty() {
            self.problem = Some("type an image reference, such as ghcr.io/acme/tools:1".to_owned());
            return None;
        }
        self.checking = true;
        self.problem = None;
        Some(Effect::CheckImage(reference.to_owned()))
    }

    fn field(&mut self, field: Field) -> &mut String {
        match field {
            Field::Url => &mut self.url,
            Field::Branch => &mut self.branch,
        }
    }

    /// Goes on from the URL to its branch, or past both when the URL is left empty, once what
    /// is typed makes a repository.
    fn submit_repository(&mut self, field: Field) -> Option<Effect> {
        let after = if self.offer.reach.is_some() {
            Step::Reach
        } else {
            Step::Summary
        };
        let checked = match (field, self.typed_repository()) {
            (_, None) => Ok(after),
            (Field::Url, Some(_)) => {
                Repository::new(&self.url, None).map(|_| Step::Repository(Field::Branch))
            }
            (Field::Branch, Some(typed)) => typed.map(|_| after),
        };
        self.go_on(checked);
        None
    }

    /// Goes on to the summary once the ports typed make a reach, or none is typed.
    fn submit_reach(&mut self) -> Option<Effect> {
        let checked = self.typed_reach().transpose().map(|_| Step::Summary);
        self.go_on(checked);
        None
    }

    /// Goes on to `checked`'s step, or stays, showing why not.
    fn go_on(&mut self, checked: corral_core::Result<Step>) {
        match checked {
            Ok(step) => {
                self.problem = None;
                self.step = step;
            }
            Err(Error::Invalid(why)) => self.problem = Some(why),
            Err(error) => self.problem = Some(error.to_string()),
        }
    }

    fn make(&mut self) -> Effect {
        self.step = Step::Making(Phase::Creating);
        self.seconds = 0;
        let spec = Spec {
            image: Some(self.image_spec()),
            size: self.offer.sizes.get(self.size).map(|size| size.key.clone()),
            setup: Some(
                self.chosen_entries()
                    .filter(|entry| !entry.required())
                    .map(|entry| entry.id.clone())
                    .collect(),
            ),
            repository: self.repository().map(|repository| RepositorySpec {
                url: repository.url().to_owned(),
                branch: repository.branch().map(str::to_owned),
            }),
            reach: self.reach().map(|reach| ReachSpec {
                ports: reach.ports().iter().map(ToString::to_string).collect(),
            }),
        };
        Effect::Make(Create {
            username: self.login(),
            spec,
        })
    }

    /// Takes a typed answer to the step's question; an empty one keeps what is there.
    fn answer(&mut self, answer: &str) -> Option<Effect> {
        match self.step {
            Step::Name => {
                if !answer.is_empty() {
                    answer.clone_into(&mut self.name);
                }
                self.submit_name()
            }
            Step::Image => {
                let count = self.image_count();
                self.pick(answer, count).map(|image| self.image = image)?;
                self.next()
            }
            Step::Reference => {
                if !answer.is_empty() {
                    answer.clone_into(&mut self.reference);
                }
                self.submit_reference()
            }
            Step::Size => {
                let count = self.offer.sizes.len();
                self.pick(answer, count).map(|size| self.size = size)?;
                self.next()
            }
            Step::Setup => {
                self.choose(answer)?;
                self.next()
            }
            Step::Repository(field) => {
                answer.clone_into(self.field(field));
                self.submit_repository(field)
            }
            Step::Reach => {
                answer.clone_into(&mut self.ports);
                self.submit_reach()
            }
            Step::Summary => match answer.to_ascii_lowercase().as_str() {
                "" | "y" | "yes" => Some(self.make()),
                "n" | "no" => {
                    self.restart();
                    None
                }
                _ => {
                    self.problem = Some("answer y to create it, or n to change it".to_owned());
                    None
                }
            },
            Step::Failed(_) => {
                self.restart();
                None
            }
            Step::Making(_) => None,
        }
    }

    /// The option an answer numbers from 1, or the one picked for an empty answer.
    fn pick(&mut self, answer: &str, count: usize) -> Option<usize> {
        let picked = match self.step {
            Step::Image => self.image,
            _ => self.size,
        };
        if answer.is_empty() {
            return Some(picked);
        }
        match answer.parse::<usize>() {
            Ok(n) if (1..=count).contains(&n) => Some(n - 1),
            _ => {
                self.problem = Some(format!("answer with a number from 1 to {count}"));
                None
            }
        }
    }

    /// Chooses exactly the entries an answer numbers among those it may leave out, or none of
    /// them for `none`.
    fn choose(&mut self, answer: &str) -> Option<()> {
        if answer.is_empty() {
            return Some(());
        }
        let toggles: Vec<usize> = self.toggles().map(|(at, _)| at).collect();
        let count = toggles.len();
        let mut chosen: Vec<bool> = self
            .offer
            .entries
            .iter()
            .map(OfferedEntry::required)
            .collect();
        if answer != "none" {
            for part in answer.split([' ', ',']).filter(|part| !part.is_empty()) {
                match part.parse::<usize>() {
                    Ok(n) if (1..=count).contains(&n) => chosen[toggles[n - 1]] = true,
                    _ => {
                        self.problem =
                            Some(format!("answer with numbers from 1 to {count}, or none"));
                        return None;
                    }
                }
            }
        }
        self.chosen = chosen;
        Some(())
    }

    /// Back to the first question, every choice kept.
    fn restart(&mut self) {
        self.problem = None;
        self.step = if self.offer.name.is_none() {
            Step::Name
        } else {
            Step::Image
        };
    }
}

impl Program for Installer {
    type Event = Event;
    type Effect = Effect;
    type Outcome = Outcome;

    fn handle(&mut self, event: Event) -> Vec<Effect> {
        Installer::handle(self, event).into_iter().collect()
    }

    fn key(key: Key) -> Event {
        Event::Key(key)
    }

    fn answer(line: String) -> Event {
        Event::Answer(line)
    }

    fn render(&self, frame: &mut Frame) {
        screen::render(self, frame);
    }

    fn intro(&self) -> String {
        lines::intro(self)
    }

    fn shown(&self) -> Shown {
        lines::shown(self)
    }

    fn tick(&self) -> bool {
        matches!(self.step, Step::Making(_))
    }

    fn done(&self) -> Option<Outcome> {
        self.ended
    }
}

/// Runs the installer's effects against Corral, and keeps the way into the sandbox made.
pub(crate) struct InstallerRun {
    link: Arc<Link>,
    /// When the phase of making began, which its seconds count from.
    began: Mutex<Instant>,
    entered: Arc<OnceLock<Result<Arc<Bridge>, String>>>,
}

impl InstallerRun {
    pub(crate) fn new(link: Arc<Link>) -> Self {
        Self {
            link,
            began: Mutex::new(Instant::now()),
            entered: Arc::default(),
        }
    }

    /// The bridge into the sandbox made, or why the connection reaches none.
    pub(crate) fn entered(&self) -> Result<Arc<Bridge>, String> {
        self.entered
            .get()
            .cloned()
            .expect("the installer is made only once it entered")
    }

    fn begin_phase(&self) {
        *self.began.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }
}

impl Run<Installer> for InstallerRun {
    fn start(&self, effect: Effect) -> Running<Event> {
        let link = self.link.clone();
        match effect {
            Effect::CheckImage(reference) => {
                Box::pin(async move { Event::ImageChecked(check(link, reference).await) })
            }
            Effect::Make(create) => {
                self.begin_phase();
                Box::pin(async move { Event::Made(make(link, create).await) })
            }
            Effect::Enter => {
                self.begin_phase();
                let entered = self.entered.clone();
                Box::pin(async move {
                    let _ = entered.set(link.bridge().await);
                    Event::Entered
                })
            }
            Effect::Leave => unreachable!("the lobby starts no effect of a program that is done"),
        }
    }

    fn ticked(&self) -> Event {
        let began = *self.began.lock().unwrap_or_else(PoisonError::into_inner);
        Event::Seconds(began.elapsed().as_secs())
    }
}

/// Why no sandbox can be made from the image `reference`, if none can.
pub(crate) async fn check(link: Arc<Link>, reference: String) -> Option<String> {
    link.server()
        .check_image(&reference)
        .await
        .unwrap_or_else(|error| {
            warn!(%error, "could not ask Corral to check an image");
            Some(unreachable())
        })
}

async fn make(link: Arc<Link>, create: Create) -> Result<(), String> {
    match link.server().create(&create).await {
        Ok(Created::Made { made }) => {
            let Create { username, .. } = &create;
            let (name, image, size) = (&made.name, &made.image, &made.size);
            info!(username, %name, %image, %size, "made a sandbox from the installer");
            Ok(())
        }
        Ok(Created::Refused { reason }) => Err(reason),
        Err(error) => {
            warn!(%error, username = create.username, "could not ask Corral to make a sandbox");
            Err(unreachable())
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use corral_core::domain::Shared;

    use super::{Effect, Event, Field, Installer, Phase, Step};
    use crate::api::{
        Create, EntryKind, ImageChoice, NamedImages, Offer, OfferedEntry, ReachOffer, ReachSpec,
        RepositorySpec, SizeChoice, SizeResources, Spec,
    };
    use crate::lobby::Outcome;
    use crate::lobby::keys::Key;
    use crate::lobby::program::Program;
    use crate::lobby::words;

    pub(crate) fn offer(name: Option<&str>) -> Offer {
        let image = |key: &str, label: &str| ImageChoice {
            key: key.to_owned(),
            label: label.to_owned(),
        };
        let size = |key: &str, label: &str, cpu_millis: u64, gib: u64| SizeChoice {
            key: key.to_owned(),
            label: label.to_owned(),
            resources: Some(SizeResources {
                cpu_millis,
                memory_bytes: gib << 30,
                home_bytes: 10 << 30,
            }),
        };
        let entry = |id: &str, kind, name: &str, secret, apply_to_new| OfferedEntry {
            id: id.to_owned(),
            kind,
            name: name.to_owned(),
            secret,
            template: false,
            apply_to_new,
            shared: None,
            shadowed: false,
        };
        Offer {
            handle: "adam".to_owned(),
            name: name.map(str::to_owned),
            images: vec![image("base", "Base"), image("tools", "Tools")],
            named_images: Some(NamedImages {
                registries: vec!["ghcr.io/acme".to_owned()],
                max_bytes: 500 << 20,
            }),
            sizes: vec![
                size("small", "Small", 1000, 2),
                size("large", "Large", 4000, 8),
            ],
            default_image: "tools".to_owned(),
            default_size: "small".to_owned(),
            entries: vec![
                OfferedEntry {
                    shared: Some(Shared::Required),
                    ..entry(
                        "id-0",
                        EntryKind::Variable,
                        "ANTHROPIC_BASE_URL",
                        false,
                        true,
                    )
                },
                entry("id-1", EntryKind::Variable, "GH_TOKEN", true, true),
                entry("id-2", EntryKind::File, ".gitconfig", false, false),
            ],
            reach: None,
        }
    }

    /// The offer of `new`, with reach on any port, or on only `allowed`.
    pub(crate) fn reaching(allowed: Option<&[&str]>) -> Offer {
        Offer {
            reach: Some(ReachOffer {
                ports: allowed.map(|ports| ports.iter().map(|&port| port.to_owned()).collect()),
            }),
            ..offer(Some("new"))
        }
    }

    fn keys(installer: &mut Installer, keys: &[Key]) -> Vec<Effect> {
        keys.iter()
            .filter_map(|&key| installer.handle(Event::Key(key)))
            .collect()
    }

    fn typed(text: &str) -> Vec<Key> {
        text.chars().map(Key::Char).collect()
    }

    fn make(image: &str, size: &str, setup: &[&str]) -> Effect {
        Effect::Make(Create {
            username: "new.adam".to_owned(),
            spec: Spec {
                image: Some(image.to_owned()),
                size: Some(size.to_owned()),
                setup: Some(setup.iter().map(|&id| id.to_owned()).collect()),
                repository: None,
                reach: None,
            },
        })
    }

    fn spec_made(effects: &[Effect]) -> Spec {
        match effects {
            [Effect::Make(create)] => create.spec.clone(),
            other => panic!("not one make: {other:?}"),
        }
    }

    fn repository_made(effects: &[Effect]) -> Option<RepositorySpec> {
        spec_made(effects).repository
    }

    #[test]
    fn reach_is_asked_for_after_the_repository_only_where_it_is_offered() {
        let mut installer = Installer::new(offer(Some("new")));
        assert!(!installer.steps().contains(&Step::Reach));
        keys(&mut installer, &[Key::Enter; 4]);
        assert_eq!(installer.step, Step::Summary);

        let mut installer = Installer::new(reaching(None));
        assert_eq!(
            installer.steps(),
            [
                Step::Image,
                Step::Size,
                Step::Setup,
                Step::Repository(Field::Url),
                Step::Reach,
                Step::Summary
            ]
        );
        keys(&mut installer, &[Key::Enter; 4]);
        assert_eq!(installer.step, Step::Reach);
        assert_eq!(keys(&mut installer, &typed("q")), []);
        assert_eq!(installer.ports, "q");
        keys(&mut installer, &[Key::Backspace, Key::Enter]);
        assert_eq!(installer.step, Step::Summary);
        assert_eq!(words::chosen_reach(&installer), "none");

        keys(&mut installer, &[Key::Left]);
        assert_eq!(installer.step, Step::Reach);
        keys(&mut installer, &typed("8080/tcp, 9000/udp"));
        keys(&mut installer, &[Key::Enter]);
        assert_eq!(installer.step, Step::Summary);
        assert_eq!(words::chosen_reach(&installer), "8080/tcp, 9000/udp");
        assert_eq!(
            spec_made(&keys(&mut installer, &[Key::Enter])).reach,
            Some(ReachSpec {
                ports: vec!["8080/tcp".to_owned(), "9000/udp".to_owned()],
            })
        );

        let mut installer = Installer::new(reaching(None));
        keys(&mut installer, &[Key::Enter; 4]);
        keys(&mut installer, &[Key::Up]);
        assert_eq!(installer.step, Step::Repository(Field::Url));
        keys(&mut installer, &typed("git@github.com:me/x.git"));
        keys(&mut installer, &[Key::Enter, Key::Enter]);
        assert_eq!(installer.step, Step::Reach);
        keys(&mut installer, &[Key::Up]);
        assert_eq!(installer.step, Step::Repository(Field::Branch));
    }

    #[test]
    fn ports_outside_the_rule_show_the_rule_they_break_until_they_change() {
        let mut installer = Installer::new(reaching(None));
        keys(&mut installer, &[Key::Enter; 4]);
        let seventeen: Vec<String> = (1..=17).map(|n| format!("{}/tcp", 8000 + n)).collect();
        let seventeen = seventeen.join(" ");
        for (ports, problem) in [
            (
                "8080",
                "port \"8080\" must be a number and tcp or udp, such as 8080/tcp",
            ),
            ("8080/tcp 22/udp", "port 22 is the sandbox's SSH port"),
            ("80/tcp,80/tcp", "port 80/tcp is listed twice"),
            (seventeen.as_str(), "a reach lists at most 16 ports"),
        ] {
            installer.handle(Event::Answer(ports.to_owned()));
            assert_eq!(
                (&installer.step, installer.problem.as_deref()),
                (&Step::Reach, Some(problem)),
                "{ports}"
            );
        }
        keys(&mut installer, &[Key::Backspace]);
        assert_eq!(installer.problem, None);
        installer.handle(Event::Answer(" 53/udp ".to_owned()));
        assert_eq!(installer.step, Step::Summary);
        assert_eq!(words::chosen_reach(&installer), "53/udp");
        installer.handle(Event::Answer("n".to_owned()));
        for answer in ["", "", "", ""] {
            installer.handle(Event::Answer(answer.to_owned()));
        }
        assert_eq!(installer.step, Step::Reach);
        installer.handle(Event::Answer(String::new()));
        assert_eq!(words::chosen_reach(&installer), "none");
        let made = installer.handle(Event::Answer("y".to_owned()));
        assert_eq!(spec_made(made.as_slice()).reach, None);
    }

    #[test]
    fn the_defaults_and_the_entries_for_new_sandboxes_come_chosen() {
        let mut installer = Installer::new(offer(Some("new")));
        assert_eq!(installer.step, Step::Image);
        let made = keys(&mut installer, &[Key::Enter; 5]);
        assert_eq!(made, [make("tools", "small", &["id-1"])]);
        assert_eq!(installer.step, Step::Making(Phase::Creating));
    }

    #[test]
    fn the_person_picks_a_size_and_entries_then_goes_back_and_forth() {
        let mut installer = Installer::new(offer(Some("new")));
        let effects = keys(
            &mut installer,
            &[
                Key::Up,
                Key::Enter,
                Key::Down,
                Key::Down,
                Key::Enter,
                Key::Char(' '),
                Key::Down,
                Key::Char(' '),
                Key::Enter,
                Key::Enter,
                Key::Left,
                Key::Up,
                Key::Left,
                Key::Up,
                Key::Enter,
                Key::Enter,
                Key::Enter,
            ],
        );
        assert_eq!(effects, Vec::<Effect>::new());
        assert_eq!(installer.step, Step::Summary);
        assert_eq!(
            keys(&mut installer, &[Key::Enter]),
            [make("base", "small", &["id-2"])]
        );
    }

    #[test]
    fn a_required_entry_cannot_be_toggled() {
        let mut installer = Installer::new(offer(Some("new")));
        keys(&mut installer, &[Key::Enter, Key::Enter]);
        assert_eq!(installer.step, Step::Setup);
        keys(
            &mut installer,
            &[Key::Up, Key::Up, Key::Char(' '), Key::Char('x')],
        );
        assert_eq!(installer.entry, 0);
        assert_eq!(
            words::chosen_setup(&installer),
            "ANTHROPIC_BASE_URL, GH_TOKEN"
        );
        installer.handle(Event::Answer("none".to_owned()));
        assert_eq!(words::chosen_setup(&installer), "ANTHROPIC_BASE_URL");
        installer.handle(Event::Answer(String::new()));
        assert_eq!(
            installer.handle(Event::Answer("y".to_owned())),
            Some(make("tools", "small", &[]))
        );
    }

    #[test]
    fn an_offered_entry_is_set_aside_only_while_the_members_own_is_chosen() {
        let offered = |id: &str, kind, name: &str| OfferedEntry {
            id: id.to_owned(),
            kind,
            name: name.to_owned(),
            secret: false,
            template: false,
            apply_to_new: true,
            shared: Some(Shared::Offered),
            shadowed: true,
        };
        let mut offer = offer(Some("new"));
        offer.entries.splice(
            1..1,
            [
                offered("id-3", EntryKind::Variable, "GH_TOKEN"),
                offered("id-4", EntryKind::File, ".gitconfig"),
            ],
        );
        let attached = |installer: &Installer| -> Vec<String> {
            installer
                .chosen_entries()
                .map(|entry| entry.id.clone())
                .collect()
        };
        let mut installer = Installer::new(offer);
        keys(&mut installer, &[Key::Enter, Key::Enter]);
        assert_eq!(attached(&installer), ["id-0", "id-4", "id-1"]);

        keys(&mut installer, &[Key::Char(' ')]);
        assert_eq!(attached(&installer), ["id-0", "id-4", "id-1"]);
        keys(&mut installer, &[Key::Down, Key::Char(' ')]);
        assert_eq!(attached(&installer), ["id-0", "id-1"]);
        keys(&mut installer, &[Key::Char(' ')]);
        assert_eq!(attached(&installer), ["id-0", "id-4", "id-1"]);

        keys(&mut installer, &[Key::Down, Key::Down, Key::Char(' ')]);
        assert_eq!(attached(&installer), ["id-0", "id-1", "id-2"]);
        keys(&mut installer, &[Key::Up, Key::Char(' ')]);
        assert_eq!(attached(&installer), ["id-0", "id-3", "id-2"]);
        assert_eq!(
            keys(&mut installer, &[Key::Enter; 3]),
            [make("tools", "small", &["id-3", "id-2"])]
        );
    }

    #[test]
    fn an_empty_repository_skips_the_branch() {
        let mut installer = Installer::new(offer(Some("new")));
        keys(&mut installer, &[Key::Enter; 3]);
        assert_eq!(installer.step, Step::Repository(Field::Url));
        keys(&mut installer, &[Key::Enter]);
        assert_eq!(installer.step, Step::Summary);
        assert_eq!(words::chosen_repository(&installer), "none");

        keys(&mut installer, &[Key::Left]);
        assert_eq!(installer.step, Step::Repository(Field::Url));
        keys(
            &mut installer,
            &typed("https://github.com/adamaq01/corral.git"),
        );
        keys(&mut installer, &[Key::Enter]);
        assert_eq!(installer.step, Step::Repository(Field::Branch));
        keys(&mut installer, &[Key::Enter]);
        assert_eq!(installer.step, Step::Summary);
        assert_eq!(
            words::chosen_repository(&installer),
            "https://github.com/adamaq01/corral.git"
        );
        keys(&mut installer, &[Key::Left]);
        assert_eq!(installer.step, Step::Repository(Field::Branch));
        keys(&mut installer, &typed("main"));
        keys(&mut installer, &[Key::Enter]);
        assert_eq!(
            words::chosen_repository(&installer),
            "https://github.com/adamaq01/corral.git (main)"
        );
        assert_eq!(
            repository_made(&keys(&mut installer, &[Key::Enter])),
            Some(RepositorySpec {
                url: "https://github.com/adamaq01/corral.git".to_owned(),
                branch: Some("main".to_owned()),
            })
        );

        let mut installer = Installer::new(offer(Some("new")));
        for answer in ["", "", ""] {
            installer.handle(Event::Answer(answer.to_owned()));
        }
        assert_eq!(installer.step, Step::Repository(Field::Url));
        installer.handle(Event::Answer(String::new()));
        assert_eq!(installer.step, Step::Summary);
        assert_eq!(repository_made(&keys(&mut installer, &[Key::Enter])), None);
    }

    #[test]
    fn a_bad_repository_url_shows_its_problem() {
        let mut installer = Installer::new(offer(Some("new")));
        keys(&mut installer, &[Key::Enter; 3]);
        keys(&mut installer, &typed("ftp://example.com/x.git"));
        keys(&mut installer, &[Key::Enter]);
        assert_eq!(
            (&installer.step, installer.problem.as_deref()),
            (
                &Step::Repository(Field::Url),
                Some("the repository must be an https://, ssh:// or git@host:path address")
            )
        );
        keys(&mut installer, &[Key::Backspace; 23]);
        assert_eq!(installer.problem, None);
        keys(
            &mut installer,
            &typed("https://me:tok3n@github.com/me/x.git"),
        );
        keys(&mut installer, &[Key::Enter]);
        assert_eq!(installer.step, Step::Repository(Field::Url));
        let problem = installer.problem.clone().unwrap_or_default();
        assert!(
            problem.starts_with("the repository URL carries a login"),
            "{problem}"
        );
        assert!(!problem.contains("tok3n"), "{problem}");

        installer.handle(Event::Answer("git@github.com:me/x.git".to_owned()));
        installer.handle(Event::Answer("-x".to_owned()));
        assert_eq!(
            (&installer.step, installer.problem.as_deref()),
            (
                &Step::Repository(Field::Branch),
                Some("branch \"-x\" is not a git branch name")
            )
        );
        keys(&mut installer, &[Key::Up]);
        assert_eq!(
            (&installer.step, installer.problem.as_deref()),
            (&Step::Repository(Field::Url), None)
        );
    }

    #[test]
    fn esc_or_q_leaves_at_any_step_before_making_and_q_is_typed_in_a_field() {
        for steps in [0, 1, 2, 4] {
            let mut installer = Installer::new(offer(Some("new")));
            keys(&mut installer, &vec![Key::Enter; steps]);
            assert_eq!(keys(&mut installer, &[Key::Char('q')]), [Effect::Leave]);
            let mut installer = Installer::new(offer(Some("new")));
            keys(&mut installer, &vec![Key::Enter; steps]);
            assert_eq!(keys(&mut installer, &[Key::Esc]), [Effect::Leave]);
        }
        let mut installer = Installer::new(offer(None));
        assert_eq!(keys(&mut installer, &typed("q")), []);
        assert_eq!(installer.name, "q");
        assert_eq!(keys(&mut installer, &[Key::Interrupt]), [Effect::Leave]);

        let mut installer = Installer::new(offer(Some("new")));
        keys(&mut installer, &[Key::Enter; 3]);
        assert_eq!(keys(&mut installer, &typed("q")), []);
        assert_eq!(installer.url, "q");
        assert_eq!(keys(&mut installer, &[Key::Esc]), [Effect::Leave]);

        let mut installer = Installer::new(offer(Some("new")));
        keys(&mut installer, &[Key::Enter; 5]);
        assert_eq!(keys(&mut installer, &[Key::Esc, Key::Char('q')]), []);
    }

    #[test]
    fn a_bare_login_names_its_sandbox_first_and_a_bad_name_says_why() {
        let mut installer = Installer::new(offer(None));
        assert_eq!(installer.step, Step::Name);
        keys(&mut installer, &typed("Bad_name"));
        keys(&mut installer, &[Key::Enter]);
        assert_eq!(installer.step, Step::Name);
        assert_eq!(
            installer.problem.as_deref(),
            Some("sandbox name \"Bad_name\" must match [a-z0-9-]{1,32}")
        );
        keys(&mut installer, &[Key::Backspace; 8]);
        keys(&mut installer, &typed("new"));
        assert_eq!(installer.problem, None);
        keys(&mut installer, &[Key::Enter]);
        assert_eq!(installer.step, Step::Image);
        keys(&mut installer, &[Key::Left]);
        assert_eq!(installer.step, Step::Name);
        assert_eq!(
            keys(&mut installer, &[Key::Enter; 6]),
            [make("tools", "small", &["id-1"])]
        );
    }

    #[test]
    fn another_image_is_checked_before_the_size_and_its_problem_shows_until_it_changes() {
        let mut installer = Installer::new(offer(Some("new")));
        keys(
            &mut installer,
            &[Key::Down, Key::Down, Key::Down, Key::Enter],
        );
        assert_eq!(installer.step, Step::Reference);
        assert_eq!(keys(&mut installer, &[Key::Enter]), []);
        assert!(installer.problem.is_some());
        let checked = keys(&mut installer, &typed("debian:13"));
        assert_eq!(checked, Vec::<Effect>::new());
        assert_eq!(
            keys(&mut installer, &[Key::Enter]),
            [Effect::CheckImage("debian:13".to_owned())]
        );
        assert_eq!(keys(&mut installer, &[Key::Enter, Key::Char('x')]), []);
        installer.handle(Event::ImageChecked(Some(
            "not from ghcr.io/acme".to_owned(),
        )));
        assert_eq!(
            (&installer.step, installer.problem.as_deref()),
            (&Step::Reference, Some("not from ghcr.io/acme"))
        );
        keys(&mut installer, &[Key::Backspace; 9]);
        keys(&mut installer, &typed("ghcr.io/acme/tools:1"));
        assert_eq!(installer.problem, None);
        keys(&mut installer, &[Key::Enter]);
        installer.handle(Event::ImageChecked(None));
        assert_eq!(installer.step, Step::Size);
        keys(&mut installer, &[Key::Left]);
        assert_eq!(installer.step, Step::Reference);
        keys(&mut installer, &[Key::Up]);
        assert_eq!(installer.step, Step::Image);
    }

    #[test]
    fn a_refused_make_shows_why_and_goes_back_to_the_summary() {
        let mut installer = Installer::new(offer(Some("new")));
        keys(&mut installer, &[Key::Enter; 5]);
        installer.handle(Event::Made(Err("at most 3 sandboxes per user".to_owned())));
        assert_eq!(
            installer.step,
            Step::Failed("at most 3 sandboxes per user".to_owned())
        );
        keys(&mut installer, &[Key::Enter]);
        assert_eq!(installer.step, Step::Summary);
        assert_eq!(keys(&mut installer, &[Key::Enter]).len(), 1);
        installer.handle(Event::Made(Ok(())));
        installer.handle(Event::Seconds(4));
        assert_eq!(
            (&installer.step, installer.seconds),
            (&Step::Making(Phase::Starting), 4)
        );
    }

    #[test]
    fn a_returning_installer_ends_made_without_entering_the_sandbox() {
        let mut installer = Installer::returning(offer(None));
        assert_eq!(installer.step, Step::Name);
        keys(&mut installer, &typed("new"));
        assert_eq!(
            keys(&mut installer, &[Key::Enter; 6]),
            [make("tools", "small", &["id-1"])]
        );
        installer.handle(Event::Made(Err("at most 3 sandboxes per user".to_owned())));
        assert_eq!(installer.done(), None);
        keys(&mut installer, &[Key::Enter]);
        keys(&mut installer, &[Key::Enter]);
        assert_eq!(installer.handle(Event::Made(Ok(()))), None);
        assert_eq!(installer.done(), Some(Outcome::Made));
    }

    #[test]
    fn typed_answers_pick_by_number_and_an_empty_one_keeps_the_choice() {
        let mut installer = Installer::new(offer(None));
        let answer = |installer: &mut Installer, text: &str| {
            installer.handle(Event::Answer(text.to_owned()))
        };
        assert_eq!(answer(&mut installer, " new "), None);
        assert_eq!(answer(&mut installer, "9"), None);
        assert_eq!(
            installer.problem.as_deref(),
            Some("answer with a number from 1 to 3")
        );
        assert_eq!(answer(&mut installer, ""), None);
        assert_eq!(answer(&mut installer, "2"), None);
        assert_eq!(installer.step, Step::Setup);
        assert_eq!(answer(&mut installer, "2 x"), None);
        assert!(installer.problem.is_some());
        assert_eq!(answer(&mut installer, "2"), None);
        assert_eq!(answer(&mut installer, ""), None);
        assert_eq!(answer(&mut installer, "n"), None);
        assert_eq!(installer.step, Step::Name);
        for text in ["", "", "", "", ""] {
            assert_eq!(answer(&mut installer, text), None);
        }
        assert_eq!(
            answer(&mut installer, "yes"),
            Some(make("tools", "large", &["id-2"]))
        );
        installer.handle(Event::Made(Err("no".to_owned())));
        answer(&mut installer, "");
        assert_eq!(installer.step, Step::Name);
        assert_eq!(installer.name, "new");
    }
}
