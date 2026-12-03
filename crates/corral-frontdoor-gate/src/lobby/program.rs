//! What the lobby runs on a terminal: a program, which turns events into effects and shows its
//! state, and the runner of its effects, which runs each one to the event it ends with.

use std::pin::Pin;

use ratatui::Frame;

use super::keys::Key;
use super::lines::Shown;

/// How the installer ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The person left, with nothing made.
    Left,
    /// The sandbox is made, and the connection goes on into it unless it cannot.
    Made,
}

/// An effect running to the event it ends with.
pub(crate) type Running<E> = Pin<Box<dyn Future<Output = E> + Send>>;

pub(crate) trait Program {
    type Event;
    type Effect;
    /// How it ends.
    type Outcome;

    /// Takes an event, and asks for the effects it makes.
    fn handle(&mut self, event: Self::Event) -> Vec<Self::Effect>;
    /// The event for a key pressed.
    fn key(key: Key) -> Self::Event;
    /// The event for a line typed in answer.
    fn answer(line: String) -> Self::Event;
    /// Draws it on a full screen.
    fn render(&self, frame: &mut Frame);
    /// What it opens with on lines.
    fn intro(&self) -> String;
    /// What it says on lines now.
    fn shown(&self) -> Shown;
    /// Whether it wants a tick each second.
    fn tick(&self) -> bool;
    /// How it ended, once it has: the effects it asked for last then never start.
    fn done(&self) -> Option<Self::Outcome>;
}

/// Runs the effects of a program.
pub(crate) trait Run<P: Program> {
    fn start(&self, effect: P::Effect) -> Running<P::Event>;
    /// The event for a second's tick.
    fn ticked(&self) -> P::Event;
}
