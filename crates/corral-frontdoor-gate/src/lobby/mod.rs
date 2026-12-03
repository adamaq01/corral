//! The lobby: where a connection to a sandbox that does not exist yet chooses how it is made,
//! then continues into it on the same channel. A terminal gets an installer, full screen or on
//! lines; `corral-new` reads a spec on stdin, for scripts. The console runs on its terminal loop
//! too.

mod backend;
pub(crate) mod installer;
mod keys;
mod lines;
mod program;
mod screen;
mod script;
mod words;

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use russh::{ChannelId, ChannelMsg};
use tracing::warn;

pub(crate) use self::keys::Key;
pub(crate) use self::lines::{Lines, Shown};
pub(crate) use self::program::{Outcome, Program, Run, Running};
pub(crate) use self::screen::picked;
#[cfg(test)]
pub(crate) use self::screen::tests::drawn_at;
pub(crate) use script::{is_console, is_script, run as script};
pub(crate) use words::{LEFT, progress};

use self::installer::{Installer, InstallerRun};
use self::screen::Screen;
use crate::api::Entered;
use crate::bridge::Bridge;
use crate::link::{Link, unreachable};
use crate::relay::FromClient;
use crate::session::Terminal;

const TICK: Duration = Duration::from_secs(1);

/// How a program shows on the client's terminal.
pub(crate) trait View<P: Program> {
    fn open(&mut self, program: &P) -> String;
    /// The events in what the terminal sent, with what to echo of it in `echo`.
    fn input(&mut self, data: &[u8], echo: &mut String) -> Vec<P::Event>;
    fn show(&mut self, program: &P) -> String;
    fn resize(&mut self, cols: u16, rows: u16);
    /// Gives the terminal back as it was.
    fn close(&mut self) -> String;
}

/// Where a shell on a terminal goes from the lobby.
pub(crate) enum Passed {
    /// Its login names a sandbox that exists: no lobby.
    Through,
    /// Into the sandbox it made.
    Reached(Arc<Bridge>),
    /// The person left, with nothing made.
    Left,
    /// Why it reaches no sandbox.
    Refused(String),
    /// The client closed the channel.
    Gone,
}

/// Runs the lobby on a shell's terminal when its login names no sandbox yet.
pub(crate) async fn interactive(
    link: &Arc<Link>,
    id: ChannelId,
    terminal: &mut Terminal,
    env: &[(String, String)],
    from_client: &mut FromClient,
) -> Passed {
    let offer = match link.server().enter(&link.username).await {
        Ok(Entered::Sandbox) => return Passed::Through,
        Ok(Entered::Lobby { offer }) => offer,
        Ok(Entered::Refused { reason }) => return Passed::Refused(reason),
        Err(error) => {
            warn!(%error, username = link.username, "could not ask Corral for the lobby");
            return Passed::Refused(unreachable());
        }
    };
    let mut installer = Installer::new(offer);
    let runner = InstallerRun::new(link.clone());
    match on_terminal(
        &mut installer,
        &runner,
        link,
        id,
        terminal,
        env,
        from_client,
    )
    .await
    {
        None => Passed::Gone,
        Some(Outcome::Left) => Passed::Left,
        Some(Outcome::Made) => match runner.entered() {
            Ok(bridge) => Passed::Reached(bridge),
            Err(reason) => Passed::Refused(reason),
        },
    }
}

/// Runs `program` on the client's terminal until it is done: on lines when the terminal cannot
/// draw a full screen, as with `TERM=dumb` or no terminal at all, and without colors under
/// `NO_COLOR`. None when the client closes the channel first.
pub(crate) async fn on_terminal<P: Program, R: Run<P>>(
    program: &mut P,
    runner: &R,
    link: &Link,
    id: ChannelId,
    terminal: &mut Terminal,
    env: &[(String, String)],
    from_client: &mut FromClient,
) -> Option<P::Outcome> {
    let send = move |out: String| async move {
        if !out.is_empty() {
            let _ = link.client.data(id, out).await;
        }
    };
    let color = !env
        .iter()
        .any(|(name, value)| name == "NO_COLOR" && !value.is_empty());
    if matches!(terminal.term.as_str(), "" | "dumb") {
        run(program, runner, Lines::new(), terminal, from_client, send).await
    } else {
        let (cols, rows) = terminal.size();
        let screen = Screen::new(cols, rows, color);
        run(program, runner, screen, terminal, from_client, send).await
    }
}

/// Runs `program` on the client's terminal through `view` until it is done, each effect it asks
/// for running alongside the others to its event; none when the client closes the channel first.
async fn run<P: Program, R: Run<P>, F: Future<Output = ()>>(
    program: &mut P,
    runner: &R,
    mut view: impl View<P>,
    terminal: &mut Terminal,
    from_client: &mut FromClient,
    send: impl Fn(String) -> F,
) -> Option<P::Outcome> {
    send(view.open(program)).await;
    let mut running = FuturesUnordered::new();
    let mut tick = tokio::time::interval(TICK);
    loop {
        let mut effects = Vec::new();
        let mut out = String::new();
        tokio::select! {
            taken = from_client.next() => {
                let mut taken = taken?;
                match taken.message() {
                    ChannelMsg::Data { data } => {
                        for event in view.input(&data, &mut out) {
                            effects.extend(program.handle(event));
                        }
                    }
                    ChannelMsg::WindowChange { col_width, row_height, pix_width, pix_height } => {
                        terminal.resize(col_width, row_height, pix_width, pix_height);
                        let (cols, rows) = terminal.size();
                        view.resize(cols, rows);
                    }
                    ChannelMsg::Eof | ChannelMsg::Close => return None,
                    _ => {}
                }
            }
            Some(event) = running.next() => effects.extend(program.handle(event)),
            _ = tick.tick() => {
                if program.tick() {
                    effects.extend(program.handle(runner.ticked()));
                }
            }
        }
        if let Some(outcome) = program.done() {
            out.push_str(&view.close());
            send(out).await;
            return Some(outcome);
        }
        running.extend(effects.into_iter().map(|effect| runner.start(effect)));
        out.push_str(&view.show(program));
        send(out).await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::Frame;
    use tokio::sync::mpsc;

    use super::keys::Key;
    use super::lines::{Lines, Shown};
    use super::program::{Outcome, Program, Run, Running};
    use super::run;
    use crate::relay::FromClient;
    use crate::session::Terminal;

    const SLOW: Duration = Duration::from_millis(300);
    const FAST: Duration = Duration::from_millis(100);

    /// At its first tick asks for a slow wait, then a fast one, and is done once both ended.
    #[derive(Default)]
    struct Waiting {
        asked: bool,
        ended: Vec<&'static str>,
    }

    enum Event {
        Tick,
        Ended(&'static str),
        Typed,
    }

    impl Program for Waiting {
        type Event = Event;
        type Effect = (&'static str, Duration);
        type Outcome = Outcome;

        fn handle(&mut self, event: Event) -> Vec<(&'static str, Duration)> {
            match event {
                Event::Tick if !self.asked => {
                    self.asked = true;
                    vec![("slow", SLOW), ("fast", FAST)]
                }
                Event::Ended(name) => {
                    self.ended.push(name);
                    Vec::new()
                }
                Event::Tick | Event::Typed => Vec::new(),
            }
        }

        fn key(_: Key) -> Event {
            Event::Typed
        }

        fn answer(_: String) -> Event {
            Event::Typed
        }

        fn render(&self, _: &mut Frame) {}

        fn intro(&self) -> String {
            String::new()
        }

        fn shown(&self) -> Shown {
            Shown::Asking(String::new())
        }

        fn tick(&self) -> bool {
            !self.asked
        }

        fn done(&self) -> Option<Outcome> {
            (self.ended.len() == 2).then_some(Outcome::Made)
        }
    }

    struct Waits;

    impl Run<Waiting> for Waits {
        fn start(&self, (name, wait): (&'static str, Duration)) -> Running<Event> {
            Box::pin(async move {
                tokio::time::sleep(wait).await;
                Event::Ended(name)
            })
        }

        fn ticked(&self) -> Event {
            Event::Tick
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_loop_runs_two_effects_at_once_and_delivers_each_event() {
        let (_client, sent) = mpsc::unbounded_channel();
        let mut from_client = FromClient::sent(sent);
        let mut terminal = Terminal::default();
        let mut waiting = Waiting::default();
        let began = tokio::time::Instant::now();
        let ran = run(
            &mut waiting,
            &Waits,
            Lines::new(),
            &mut terminal,
            &mut from_client,
            |_| async {},
        );
        let outcome = tokio::time::timeout(Duration::from_secs(60), ran).await;
        assert_eq!(outcome, Ok(Some(Outcome::Made)));
        assert_eq!(waiting.ended, ["fast", "slow"]);
        assert!(began.elapsed() < SLOW + FAST, "{:?}", began.elapsed());
    }
}
