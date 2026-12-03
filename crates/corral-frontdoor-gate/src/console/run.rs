//! Runs the console's effects: its loads and actions against the public API as the login's
//! member, and the way into a sandbox through the gate.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use corral_core::domain::SandboxName;
use serde::de::IgnoredAny;
use serde_json::json;
use tracing::warn;

use super::{Action, Attachment, Console, Effect, Event, Loaded, words};
use crate::bridge::Bridge;
use crate::link::{Link, unreachable};
use crate::lobby::installer;
use crate::lobby::{Run, Running};
use crate::member::{self, MemberClient};

/// The way into the sandbox the console entered, and its name.
type Entered = Arc<Mutex<Option<(SandboxName, Arc<Bridge>)>>>;

pub(crate) struct ConsoleRun {
    client: MemberClient,
    link: Arc<Link>,
    /// When the console opened, which its seconds count from.
    opened: Instant,
    entered: Entered,
}

impl ConsoleRun {
    pub(crate) fn new(client: MemberClient, link: Arc<Link>) -> Self {
        Self {
            client,
            link,
            opened: Instant::now(),
            entered: Arc::default(),
        }
    }

    /// The way into `name`, which the console entered.
    pub(crate) fn entered(&self, name: &SandboxName) -> Arc<Bridge> {
        let entered = self.entered.lock().unwrap_or_else(PoisonError::into_inner);
        entered
            .as_ref()
            .filter(|(into, _)| into == name)
            .map(|(_, bridge)| bridge.clone())
            .expect("the console enters only a sandbox its runner reached")
    }
}

impl Run<Console> for ConsoleRun {
    fn start(&self, effect: Effect) -> Running<Event> {
        let (client, link) = (self.client.clone(), self.link.clone());
        match effect {
            Effect::Load => {
                Box::pin(async move { answered(load(&client, false).await, Event::Loaded) })
            }
            Effect::LoadSetup => {
                Box::pin(async move { answered(load(&client, true).await, Event::Loaded) })
            }
            Effect::Act(action) => {
                let entered = self.entered.clone();
                Box::pin(async move { act(&client, &link, &entered, action).await })
            }
            Effect::CheckImage(reference) => {
                Box::pin(
                    async move { Event::ImageChecked(installer::check(link, reference).await) },
                )
            }
            Effect::Leave => unreachable!("the lobby starts no effect of a program that is done"),
        }
    }

    fn ticked(&self) -> Event {
        Event::Seconds(self.opened.elapsed().as_secs())
    }
}

/// The sandboxes and the catalog, and with `setup` the entries.
async fn load(client: &MemberClient, setup: bool) -> Result<Box<Loaded>, member::Error> {
    let entries = async {
        if setup {
            client.get("/api/setup").await.map(Some)
        } else {
            Ok(None)
        }
    };
    let (sandboxes, catalog, entries) = tokio::try_join!(
        client.get("/api/sandboxes"),
        client.get("/api/catalog"),
        entries
    )?;
    Ok(Box::new(Loaded {
        sandboxes,
        catalog,
        entries,
    }))
}

/// Does `action`: into a sandbox through the gate, or else through the API.
async fn act(client: &MemberClient, link: &Link, entered: &Entered, action: Action) -> Event {
    let at = |name: &SandboxName, verb: &str| format!("/api/sandboxes/{name}/{verb}");
    let asked = match action {
        Action::Enter(name) => return enter(link, entered, name).await,
        Action::Wake(name) => post(client, &at(&name, "wake")).await,
        Action::Sleep(name) => post(client, &at(&name, "sleep")).await,
        Action::Restart(name) => post(client, &at(&name, "restart")).await,
        Action::MakeDefault(name) => post(client, &at(&name, "default")).await,
        Action::Delete(name) => client.delete(&format!("/api/sandboxes/{name}")).await,
        Action::Create(request) => client
            .post::<IgnoredAny>("/api/sandboxes", &request)
            .await
            .map(drop),
        Action::Attach(on) => client
            .put::<IgnoredAny>(&attachment(&on), &json!({}))
            .await
            .map(drop),
        Action::Detach(on) => client.delete(&attachment(&on)).await,
    };
    answered(asked, Event::Acted)
}

fn attachment(on: &Attachment) -> String {
    format!("/api/sandboxes/{}/setup/{}", on.sandbox, on.id)
}

/// Asks for one of a sandbox's actions, which take nothing more.
async fn post(client: &MemberClient, path: &str) -> Result<(), member::Error> {
    client.post::<IgnoredAny>(path, &json!({})).await.map(drop)
}

/// Opens the way into the member's sandbox `name`, waking it, for the session to go on in.
async fn enter(link: &Link, entered: &Entered, name: SandboxName) -> Event {
    let login = format!("{name}.{}", link.handle());
    match link.bridge_to(&login).await {
        Ok(bridge) => {
            *entered.lock().unwrap_or_else(PoisonError::into_inner) = Some((name, bridge));
            Event::Acted(Ok(()))
        }
        Err(reason) => Event::Acted(Err(reason)),
    }
}

/// The event for what the API answered, or the console's end once its session cannot go on.
fn answered<T>(
    answer: Result<T, member::Error>,
    event: impl FnOnce(Result<T, String>) -> Event,
) -> Event {
    match answer {
        Err(member::Error::SessionEnded) => Event::SessionEnded,
        answer => event(answer.map_err(said)),
    }
}

/// What the console says of an answer the API did not give.
pub(crate) fn said(error: member::Error) -> String {
    match error {
        member::Error::Refused(reason) => reason,
        member::Error::SessionEnded => words::SESSION_ENDED.to_owned(),
        member::Error::TimedOut => {
            warn!("Corral did not answer the console in time");
            words::TIMED_OUT.to_owned()
        }
        member::Error::Failed(error) => {
            warn!(%error, "could not ask Corral for the console");
            unreachable()
        }
    }
}
