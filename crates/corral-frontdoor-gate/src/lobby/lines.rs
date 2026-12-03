//! The lobby as questions on lines, for a terminal that cannot draw a full screen, such as one
//! with `TERM=dumb`. The client's terminal is raw, so the lobby echoes what is typed itself. It
//! asks again after each answer, and a question that changes meanwhile, as a list refreshed,
//! starts on a line of its own with what was typed so far.

use std::fmt::Write as _;
use std::marker::PhantomData;

use super::View;
use super::installer::{Field, Installer, Step};
use super::keys::{Key, keys};
use super::program::Program;
use super::words;

pub(crate) struct Lines<P> {
    line: String,
    shown: Option<Shown>,
    program: PhantomData<P>,
}

/// What a program says on lines.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Shown {
    /// A question with what goes with it, said again only once it changes.
    Asking(String),
    /// What it is doing, such as "Creating new.adam", counted in seconds over itself while the
    /// same thing lasts.
    Working { doing: String, seconds: u64 },
}

impl<P> Lines<P> {
    pub(crate) fn new() -> Self {
        Self {
            line: String::new(),
            shown: None,
            program: PhantomData,
        }
    }
}

impl<P: Program> View<P> for Lines<P> {
    fn open(&mut self, program: &P) -> String {
        program.intro() + &self.show(program)
    }

    fn input(&mut self, data: &[u8], echo: &mut String) -> Vec<P::Event> {
        let mut events = Vec::new();
        for key in keys(data) {
            match key {
                Key::Char(c) => {
                    self.line.push(c);
                    echo.push(c);
                }
                Key::Backspace => {
                    if self.line.pop().is_some() {
                        echo.push_str("\x08 \x08");
                    }
                }
                Key::Enter => {
                    echo.push_str("\r\n");
                    events.push(P::answer(std::mem::take(&mut self.line)));
                    self.shown = None;
                }
                Key::Esc | Key::Interrupt => events.push(P::key(Key::Esc)),
                Key::End if self.line.is_empty() => events.push(P::key(Key::Esc)),
                _ => {}
            }
        }
        events
    }

    fn show(&mut self, program: &P) -> String {
        let now = program.shown();
        let before = self.shown.replace(now.clone());
        match (before, now) {
            (Some(Shown::Working { doing: was, .. }), Shown::Working { doing, seconds }) => {
                let progress = words::progress(&doing, seconds);
                if was == doing {
                    format!("\r{progress}")
                } else {
                    format!("\r\n{progress}")
                }
            }
            (_, Shown::Working { doing, seconds }) => words::progress(&doing, seconds),
            (Some(Shown::Working { .. }), Shown::Asking(asking)) => format!("\r\n{asking}"),
            (before, now) if before.as_ref() == Some(&now) => String::new(),
            (Some(Shown::Asking(was)), Shown::Asking(asking))
                if !was.ends_with('\n') || !self.line.is_empty() =>
            {
                format!("\r\n{asking}{}", self.line)
            }
            (_, Shown::Asking(asking)) => asking,
        }
    }

    fn resize(&mut self, _: u16, _: u16) {}

    fn close(&mut self) -> String {
        match self.shown {
            Some(Shown::Working { .. }) => "\r\n".to_owned(),
            _ => String::new(),
        }
    }
}

/// What the installer opens with on lines.
pub(crate) fn intro(installer: &Installer) -> String {
    match &installer.offer.name {
        Some(_) => format!(
            "Corral: there is no sandbox {} yet. Answer each question to make it, or press Esc \
             to leave.\r\n",
            installer.login()
        ),
        None => format!(
            "Corral: {} has no sandbox yet. Answer each question to make one, or press Esc to \
             leave.\r\n",
            installer.offer.handle
        ),
    }
}

/// What the installer says on lines at its step.
pub(crate) fn shown(installer: &Installer) -> Shown {
    if let Step::Making(phase) = installer.step {
        return Shown::Working {
            doing: words::doing(installer, phase),
            seconds: installer.seconds,
        };
    }
    if installer.checking {
        return Shown::Asking("Checking it with its registry...\r\n".to_owned());
    }
    let mut asking = String::new();
    if let Some(problem) = &installer.problem {
        let _ = write!(asking, "Problem: {problem}\r\n");
    }
    asking.push_str(&question(installer));
    Shown::Asking(asking)
}

fn numbered(out: &mut String, items: impl IntoIterator<Item = String>) {
    for (n, item) in items.into_iter().enumerate() {
        let _ = write!(out, "  {}) {item}\r\n", n + 1);
    }
}

fn question(installer: &Installer) -> String {
    let mut out = String::new();
    match &installer.step {
        Step::Name => {
            let current = match installer.name.as_str() {
                "" => String::new(),
                name => format!(" [{name}]"),
            };
            let _ = write!(
                out,
                "Name the sandbox (a-z, 0-9 and -, up to 32){current}: "
            );
        }
        Step::Image => {
            out.push_str("Images:\r\n");
            let mut items: Vec<String> = installer.offer.images.iter().map(words::image).collect();
            if installer.offer.named_images.is_some() {
                items.push(words::ANOTHER_IMAGE.to_owned());
            }
            numbered(&mut out, items);
            let _ = write!(out, "Image [{}]: ", installer.image + 1);
        }
        Step::Reference => {
            let _ = write!(out, "{}\r\n", words::named_images(installer));
            let current = match installer.reference.trim() {
                "" => String::new(),
                reference => format!(" [{reference}]"),
            };
            let _ = write!(out, "Image reference{current}: ");
        }
        Step::Size => {
            out.push_str("Sizes:\r\n");
            numbered(&mut out, installer.offer.sizes.iter().map(words::size));
            let _ = write!(out, "Size [{}]: ", installer.size + 1);
        }
        Step::Setup => {
            out.push_str("Setup entries to attach (their values stay hidden):\r\n");
            for entry in installer.offer.entries.iter().filter(|e| e.required()) {
                let _ = write!(out, "  {}\r\n", words::fixed(entry));
            }
            numbered(
                &mut out,
                installer.toggles().map(|(at, entry)| {
                    let item = format!("{}  {}", entry.name, words::kind(entry));
                    match installer.replaced_by(at) {
                        Some(own) => format!("{item}\r\n     {}", words::replaced(own)),
                        None => item,
                    }
                }),
            );
            let chosen: Vec<String> = installer
                .toggles()
                .enumerate()
                .filter(|&(_, (at, _))| installer.gets(at))
                .map(|(n, _)| (n + 1).to_string())
                .collect();
            let chosen = if chosen.is_empty() {
                "none".to_owned()
            } else {
                chosen.join(" ")
            };
            if installer.toggles().next().is_none() {
                out.push_str("Press Enter to go on: ");
            } else {
                let _ = write!(out, "Entries, by number, or none [{chosen}]: ");
            }
        }
        Step::Repository(Field::Url) => out.push_str("Repository to clone, or empty for none: "),
        Step::Repository(Field::Branch) => out.push_str("Branch, or empty for the default: "),
        Step::Reach => {
            let _ = write!(out, "{}\r\n{}\r\n", words::REACH, words::PORTS_RULE);
            if let Some(allowed) = words::allowed_ports(installer) {
                let _ = write!(out, "{allowed}\r\n");
            }
            let _ = write!(out, "{} ", words::PORTS);
        }
        Step::Summary => {
            for line in super::screen::summary(installer, "Create it? [Y/n]: ") {
                out.push_str(&line.to_string());
                if !line.to_string().ends_with(": ") {
                    out.push_str("\r\n");
                }
            }
        }
        Step::Failed(reason) => {
            let _ = write!(
                out,
                "Could not create {}: {reason}\r\nNothing was made. Press Enter to answer \
                 again, or Esc to leave: ",
                installer.login()
            );
        }
        Step::Making(_) => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use corral_core::domain::Shared;

    use super::Lines;
    use crate::api::OfferedEntry;
    use crate::lobby::View;
    use crate::lobby::installer::tests::{offer, reaching};
    use crate::lobby::installer::{Effect, Event, Installer};

    /// Types `text` into the view, applies what it makes, and returns what the terminal shows.
    fn typed(
        lines: &mut Lines<Installer>,
        installer: &mut Installer,
        text: &str,
    ) -> (String, Vec<Effect>) {
        let mut out = String::new();
        let mut effects = Vec::new();
        for event in lines.input(text.as_bytes(), &mut out) {
            effects.extend(installer.handle(event));
        }
        out.push_str(&lines.show(installer));
        (out, effects)
    }

    #[test]
    fn each_question_numbers_its_choices_and_an_answer_moves_on() {
        let mut installer = Installer::new(offer(Some("new")));
        let mut lines = Lines::new();
        let opened = lines.open(&installer);
        assert_eq!(
            opened,
            "Corral: there is no sandbox new.adam yet. Answer each question to make it, or \
             press Esc to leave.\r\nImages:\r\n  1) Base (base)\r\n  2) Tools (tools)\r\n  3) \
             Another image\r\nImage [2]: "
        );
        let (out, _) = typed(&mut lines, &mut installer, "9\r");
        assert_eq!(
            out,
            "9\r\nProblem: answer with a number from 1 to 3\r\nImages:\r\n  1) Base (base)\r\n  \
             2) Tools (tools)\r\n  3) Another image\r\nImage [2]: "
        );
        let (out, _) = typed(&mut lines, &mut installer, "\r");
        assert!(out.ends_with("Size [1]: "), "{out:?}");
        let (out, _) = typed(&mut lines, &mut installer, "2\r");
        assert!(
            out.ends_with(
                "  = ANTHROPIC_BASE_URL  variable, required\r\n  1) GH_TOKEN  variable, secret, \
                 for new sandboxes\r\n  2) .gitconfig  file\r\nEntries, by number, or none \
                 [1]: "
            ),
            "{out:?}"
        );
        let (out, _) = typed(&mut lines, &mut installer, "none\r");
        assert_eq!(out, "none\r\nRepository to clone, or empty for none: ");
        let (out, _) = typed(&mut lines, &mut installer, "git@github.com\r");
        assert_eq!(
            out,
            "git@github.com\r\nProblem: the repository must be an https://, ssh:// or \
             git@host:path address\r\nRepository to clone, or empty for none: "
        );
        let (out, _) = typed(&mut lines, &mut installer, "git@github.com:me/x.git\r");
        assert!(
            out.ends_with("Branch, or empty for the default: "),
            "{out:?}"
        );
        let (out, _) = typed(&mut lines, &mut installer, "\r");
        assert!(
            out.contains("Setup        ANTHROPIC_BASE_URL\r\n"),
            "{out:?}"
        );
        assert!(
            out.contains("Repository   git@github.com:me/x.git\r\n"),
            "{out:?}"
        );
        assert!(out.ends_with("Create it? [Y/n]: "), "{out:?}");
        let (out, effects) = typed(&mut lines, &mut installer, "\r");
        assert_eq!(out, "\r\nCreating new.adam... 0 s");
        assert_eq!(effects.len(), 1);
        installer.handle(Event::Seconds(2));
        assert_eq!(lines.show(&installer), "\rCreating new.adam... 2 s");
        installer.handle(Event::Made(Ok(())));
        assert_eq!(lines.show(&installer), "\r\nStarting new.adam... 0 s");
        assert_eq!(lines.close(), "\r\n");
    }

    #[test]
    fn reach_is_asked_with_its_rule_and_the_ports_the_admin_allows() {
        let mut installer = Installer::new(reaching(Some(&["8080/tcp", "53/udp"])));
        let mut lines = Lines::new();
        lines.open(&installer);
        for _ in 0..3 {
            typed(&mut lines, &mut installer, "\r");
        }
        let (out, _) = typed(&mut lines, &mut installer, "\r");
        assert_eq!(
            out,
            "\r\nGive it an address on the home network, on the ports you list.\r\nUp to 16 \
             ports, each as number/tcp or number/udp, not 22.\r\nThe admin allows 8080/tcp, \
             53/udp.\r\nPorts to reach it on, or empty for none: "
        );
        let (out, _) = typed(&mut lines, &mut installer, "22/tcp\r");
        assert!(
            out.starts_with("22/tcp\r\nProblem: port 22 is the sandbox's SSH port\r\nGive it"),
            "{out:?}"
        );
        let (out, _) = typed(&mut lines, &mut installer, "8080/tcp 53/udp\r");
        assert!(out.contains("Reach        8080/tcp, 53/udp\r\n"), "{out:?}");
        assert!(out.ends_with("Create it? [Y/n]: "), "{out:?}");
    }

    #[test]
    fn required_entries_alone_leave_nothing_to_choose() {
        let mut offer = offer(Some("new"));
        offer.entries.retain(|entry| entry.shared.is_some());
        let mut installer = Installer::new(offer);
        let mut lines = Lines::new();
        lines.open(&installer);
        typed(&mut lines, &mut installer, "\r");
        let (out, _) = typed(&mut lines, &mut installer, "\r");
        assert!(
            out.ends_with(
                ":\r\n  = ANTHROPIC_BASE_URL  variable, required\r\nPress Enter to go on: "
            ),
            "{out:?}"
        );
        let (out, _) = typed(&mut lines, &mut installer, "\r");
        assert!(
            out.ends_with("Repository to clone, or empty for none: "),
            "{out:?}"
        );
    }

    #[test]
    fn an_offered_entry_says_whose_takes_its_place_and_is_chosen_without_it() {
        let mut offer = offer(Some("new"));
        let own = offer.entries[1].clone();
        offer.entries.insert(
            1,
            OfferedEntry {
                id: "id-3".to_owned(),
                secret: false,
                shared: Some(Shared::Offered),
                shadowed: true,
                ..own
            },
        );
        let mut installer = Installer::new(offer);
        let mut lines = Lines::new();
        lines.open(&installer);
        typed(&mut lines, &mut installer, "\r");
        let (out, _) = typed(&mut lines, &mut installer, "\r");
        assert!(
            out.ends_with(
                "  1) GH_TOKEN  variable, offered, for new sandboxes\r\n     Your GH_TOKEN takes \
                 the place of the shared one.\r\n  2) GH_TOKEN  variable, secret, for new \
                 sandboxes\r\n  3) .gitconfig  file\r\nEntries, by number, or none [2]: "
            ),
            "{out:?}"
        );
        for answer in ["1\r", "\r"] {
            typed(&mut lines, &mut installer, answer);
        }
        let (_, effects) = typed(&mut lines, &mut installer, "\r");
        match effects.as_slice() {
            [Effect::Make(create)] => assert_eq!(create.spec.setup, Some(vec!["id-3".to_owned()])),
            other => panic!("not one make: {other:?}"),
        }
    }

    #[test]
    fn typing_echoes_and_esc_leaves() {
        let mut installer = Installer::new(offer(None));
        let mut lines = Lines::new();
        lines.open(&installer);
        let (out, effects) = typed(&mut lines, &mut installer, "nex\x7fw");
        assert_eq!((out.as_str(), effects.len()), ("nex\x08 \x08w", 0));
        let (_, effects) = typed(&mut lines, &mut installer, "\x1b");
        assert_eq!(effects, [Effect::Leave]);
    }

    #[test]
    fn a_refused_make_says_why_and_asks_again() {
        let mut installer = Installer::new(offer(Some("new")));
        let mut lines = Lines::new();
        lines.open(&installer);
        for _ in 0..5 {
            typed(&mut lines, &mut installer, "\r");
        }
        installer.handle(Event::Made(Err("at most 3 sandboxes per user".to_owned())));
        let shown = lines.show(&installer);
        assert_eq!(
            shown,
            "\r\nCould not create new.adam: at most 3 sandboxes per user\r\nNothing was made. \
             Press Enter to answer again, or Esc to leave: "
        );
        let (out, _) = typed(&mut lines, &mut installer, "\r");
        assert!(out.ends_with("Image [2]: "), "{out:?}");
    }
}
