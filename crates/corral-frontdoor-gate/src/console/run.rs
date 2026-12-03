//! Runs the console's effects against the public API, as the login's member.

use std::time::Instant;

use tracing::warn;

use super::{Console, Effect, Event, Loaded, words};
use crate::link::unreachable;
use crate::lobby::{Run, Running};
use crate::member::{self, MemberClient};

pub(crate) struct ConsoleRun {
    client: MemberClient,
    /// When the console opened, which its seconds count from.
    opened: Instant,
}

impl ConsoleRun {
    pub(crate) fn new(client: MemberClient) -> Self {
        Self {
            client,
            opened: Instant::now(),
        }
    }
}

impl Run<Console> for ConsoleRun {
    fn start(&self, effect: Effect) -> Running<Event> {
        match effect {
            Effect::Load => {
                let client = self.client.clone();
                Box::pin(async move { Event::Loaded(load(&client).await) })
            }
            Effect::Leave => unreachable!("the lobby starts no effect of a program that is done"),
        }
    }

    fn ticked(&self) -> Event {
        Event::Seconds(self.opened.elapsed().as_secs())
    }
}

async fn load(client: &MemberClient) -> Result<Box<Loaded>, String> {
    let (sandboxes, catalog) =
        tokio::try_join!(client.get("/api/sandboxes"), client.get("/api/catalog")).map_err(said)?;
    Ok(Box::new(Loaded { sandboxes, catalog }))
}

/// What the console says of an answer the API did not give.
pub(crate) fn said(error: member::Error) -> String {
    match error {
        member::Error::Refused(reason) => reason,
        member::Error::SessionEnded => words::SESSION_ENDED.to_owned(),
        member::Error::Failed(error) => {
            warn!(%error, "could not ask Corral for the console");
            unreachable()
        }
    }
}
