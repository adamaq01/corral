use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use futures_util::lock::{Mutex as AsyncMutex, OwnedMutexGuard};

use super::lock;
use crate::domain::{HomeFiles, Port, ReachRequest, Reached, SandboxId, SandboxStatus};
use crate::ports::{
    Boot, EngineEvent, EventKind, Fact, Inspection, Readiness, SandboxEngine, SandboxSpec, Started,
    VariableMap,
};
use crate::{Error, Result};

#[derive(Clone, Debug)]
pub enum EngineCall {
    Create {
        id: SandboxId,
        spec: SandboxSpec,
    },
    Start {
        id: SandboxId,
        spec: Option<SandboxSpec>,
        boot: Boot,
        deadline: Duration,
    },
    Stop(SandboxId),
    Delete(SandboxId),
    PrivateAddress(SandboxId, Vec<Port>),
}

#[derive(Default)]
pub struct FakeEngine {
    state: Mutex<State>,
    /// Locked while stops wait.
    stops: Arc<AsyncMutex<()>>,
}

#[derive(Default)]
struct State {
    waking: bool,
    failing_creates: bool,
    refusing_stops: Option<String>,
    deletes_before_failing: Option<usize>,
    running_limit: Option<String>,
    reach_pending: bool,
    created: u8,
    sandboxes: BTreeMap<SandboxId, FakeSandbox>,
    /// The most recent first.
    events: BTreeMap<SandboxId, Vec<EngineEvent>>,
    calls: Vec<EngineCall>,
}

struct FakeSandbox {
    status: SandboxStatus,
    boot: Boot,
    /// `10.0.0.<n>` for the sandbox created `n`th.
    address: IpAddr,
    /// `10.96.0.<n>` for the sandbox created `n`th.
    private_address: Ipv4Addr,
    reach: Option<ReachRequest>,
}

impl State {
    fn sandbox(&mut self, id: &SandboxId) -> Result<&mut FakeSandbox> {
        self.sandboxes
            .get_mut(id)
            .ok_or_else(|| Error::NotFound(format!("sandbox {}", id.0)))
    }
}

impl FakeEngine {
    /// With `Some(why)`, a start from stopped is refused with `LimitReached(why)`.
    pub fn set_running_limit(&self, why: Option<&str>) {
        lock(&self.state).running_limit = why.map(str::to_owned);
    }

    /// Whether a start leaves a stopped sandbox still waking instead of ready.
    pub fn set_waking(&self, waking: bool) {
        lock(&self.state).waking = waking;
    }

    /// From now on its reach has no address, as a pool with none to give.
    pub fn set_reach_pending(&self) {
        lock(&self.state).reach_pending = true;
    }

    pub fn fail_creates(&self) {
        lock(&self.state).failing_creates = true;
    }

    /// With `Some(why)`, a stop is refused with `Conflict(why)`.
    pub fn refuse_stops(&self, why: Option<&str>) {
        lock(&self.state).refusing_stops = why.map(str::to_owned);
    }

    /// Every stop, once recorded, waits until the guard is dropped.
    pub async fn hold_stops(&self) -> OwnedMutexGuard<()> {
        self.stops.clone().lock_owned().await
    }

    /// With `Some(n)`, the next `n` deletes succeed and every later one fails; `None` stops that.
    pub fn fail_deletes_after(&self, successes: Option<usize>) {
        lock(&self.state).deletes_before_failing = successes;
    }

    /// The env of the sandbox's last boot.
    #[must_use]
    pub fn env_of(&self, id: &SandboxId) -> Option<VariableMap> {
        lock(&self.state)
            .sandboxes
            .get(id)
            .map(|sandbox| sandbox.boot.env.clone())
    }

    /// The home files of the sandbox's last boot.
    #[must_use]
    pub fn files_of(&self, id: &SandboxId) -> Option<HomeFiles> {
        lock(&self.state)
            .sandboxes
            .get(id)
            .map(|sandbox| sandbox.boot.files.clone())
    }

    /// Records an event about the sandbox, which its inspection then lists first.
    pub fn record_event(&self, id: &SandboxId, kind: EventKind, reason: &str, message: &str) {
        let event = EngineEvent {
            at: Some(Utc::now()),
            kind,
            object: format!("Sandbox {}", id.0),
            reason: reason.to_owned(),
            message: message.to_owned(),
        };
        let mut state = lock(&self.state);
        state.events.entry(id.clone()).or_default().insert(0, event);
    }

    #[must_use]
    pub fn calls(&self) -> Vec<EngineCall> {
        lock(&self.state).calls.clone()
    }
}

#[async_trait]
impl SandboxEngine for FakeEngine {
    async fn create(&self, id: &SandboxId, spec: &SandboxSpec) -> Result<()> {
        let mut state = lock(&self.state);
        state.calls.push(EngineCall::Create {
            id: id.clone(),
            spec: spec.clone(),
        });
        if state.failing_creates {
            return Err(Error::internal("fake engine", "create failed"));
        }
        if !state.sandboxes.contains_key(id) {
            state.created += 1;
            let n = state.created;
            state.sandboxes.insert(
                id.clone(),
                FakeSandbox {
                    status: SandboxStatus::Sleeping,
                    boot: Boot::default(),
                    address: IpAddr::V4(Ipv4Addr::new(10, 0, 0, n)),
                    private_address: Ipv4Addr::new(10, 96, 0, n),
                    reach: None,
                },
            );
        }
        Ok(())
    }

    async fn start(
        &self,
        id: &SandboxId,
        spec: Option<&SandboxSpec>,
        boot: Boot,
        deadline: Duration,
    ) -> Result<Started> {
        let mut state = lock(&self.state);
        state.calls.push(EngineCall::Start {
            id: id.clone(),
            spec: spec.cloned(),
            boot: boot.clone(),
            deadline,
        });
        let waking = state.waking;
        let running_limit = state.running_limit.clone();
        let sandbox = state.sandbox(id)?;
        let booted = sandbox.status == SandboxStatus::Sleeping;
        if let Some(why) = running_limit.filter(|_| booted) {
            return Err(Error::LimitReached(why));
        }
        if booted {
            sandbox.boot = boot;
            if let Some(spec) = spec {
                sandbox.reach.clone_from(&spec.reach);
            }
        }
        // A sandbox already starting is up by the next start, unless starts leave it waking.
        let readiness = if waking && sandbox.status != SandboxStatus::Running {
            sandbox.status = SandboxStatus::Starting;
            Readiness::Waking
        } else {
            sandbox.status = SandboxStatus::Running;
            Readiness::Ready
        };
        Ok(Started { readiness, booted })
    }

    async fn stop(&self, id: &SandboxId) -> Result<()> {
        lock(&self.state).calls.push(EngineCall::Stop(id.clone()));
        drop(self.stops.lock().await);
        let mut state = lock(&self.state);
        if let Some(why) = &state.refusing_stops {
            return Err(Error::Conflict(why.clone()));
        }
        state.sandbox(id)?.status = SandboxStatus::Sleeping;
        Ok(())
    }

    async fn delete(&self, id: &SandboxId) -> Result<()> {
        let mut state = lock(&self.state);
        state.calls.push(EngineCall::Delete(id.clone()));
        match &mut state.deletes_before_failing {
            Some(0) => return Err(Error::internal("fake engine", "delete failed")),
            Some(left) => *left -= 1,
            None => {}
        }
        state.sandboxes.remove(id);
        Ok(())
    }

    async fn status(&self, id: &SandboxId) -> Result<SandboxStatus> {
        Ok(lock(&self.state).sandbox(id)?.status.clone())
    }

    async fn inspect(&self, id: &SandboxId) -> Result<Inspection> {
        let state = lock(&self.state);
        let Some(sandbox) = state.sandboxes.get(id) else {
            return Ok(Inspection {
                facts: vec![Fact::new("Sandbox", None), Fact::new("Pod", None)],
                events: Vec::new(),
            });
        };
        let running = sandbox.status == SandboxStatus::Running;
        Ok(Inspection {
            facts: vec![
                Fact::new("Sandbox", id.0.clone()),
                Fact::new("Pod", running.then(|| id.0.clone())),
            ],
            events: state.events.get(id).cloned().unwrap_or_default(),
        })
    }

    async fn reach(&self, id: &SandboxId) -> Result<Option<Reached>> {
        let mut state = lock(&self.state);
        let pending = state.reach_pending;
        let sandbox = state.sandbox(id)?;
        Ok(sandbox.reach.as_ref().map(|reach| Reached {
            address: (!pending).then_some(sandbox.address),
            ports: reach.ports().to_vec(),
        }))
    }

    async fn private_address(&self, id: &SandboxId, ports: &[Port]) -> Result<Ipv4Addr> {
        let mut state = lock(&self.state);
        state
            .calls
            .push(EngineCall::PrivateAddress(id.clone(), ports.to_vec()));
        Ok(state.sandbox(id)?.private_address)
    }
}
