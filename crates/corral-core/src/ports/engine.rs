use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::time::Duration;

use async_trait::async_trait;
use secrecy::SecretString;

use super::Inspection;
use crate::Result;
use crate::domain::{
    Handle, HomeFiles, Port, ReachRequest, Reached, Resources, SandboxId, SandboxName,
    SandboxStatus, UserId, VariableName,
};

pub type VariableMap = BTreeMap<VariableName, SecretString>;

/// The home file every boot carries, relative to the home: where the sandbox reaches Corral and
/// the token of its start. The `corral` command in the sandbox reads it, and so does a connector
/// beside the sandbox.
pub const SANDBOX_FILE: &str = ".config/corral/sandbox.json";

/// What a sandbox gets when it starts from stopped.
#[derive(Clone, Debug, Default)]
pub struct Boot {
    /// The environment of its sessions.
    pub env: VariableMap,
    /// Written into its home, owned by the sandbox user, before anything else runs: each replaces
    /// whatever is at its path, with any missing directory made.
    pub files: HomeFiles,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Started {
    pub readiness: Readiness,
    /// Whether this start took the sandbox from stopped, and so applied its boot.
    pub booted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxSpec {
    pub owner: Handle,
    pub user: UserId,
    pub name: SandboxName,
    pub image: String,
    pub resources: Resources,
    /// The ports to reach it on from the home network, at an address the platform assigns.
    pub reach: Option<ReachRequest>,
    /// Whether a connector runs beside it, outside its size, for the tunnel its exposures go
    /// through.
    pub connector: bool,
}

/// Whether a started sandbox takes sessions yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    Waking,
}

/// Converges a sandbox, named by the id core gave it, to a state. Every method is idempotent.
#[async_trait]
pub trait SandboxEngine: Send + Sync {
    /// Provisions the sandbox without starting it.
    async fn create(&self, id: &SandboxId, spec: &SandboxSpec) -> Result<()>;
    /// Starts a stopped sandbox with `boot` and waits up to `deadline` for it to take sessions. A
    /// stopped sandbox is first remade from `spec`, its home kept, where it differs from what
    /// the sandbox was made from; without a spec it runs as it was last made. A running sandbox
    /// is left as it is, `spec` and `boot` unused. Refuses with `LimitReached` beyond the
    /// running limit.
    async fn start(
        &self,
        id: &SandboxId,
        spec: Option<&SandboxSpec>,
        boot: Boot,
        deadline: Duration,
    ) -> Result<Started>;
    /// Returns once the sandbox no longer runs.
    async fn stop(&self, id: &SandboxId) -> Result<()>;
    async fn delete(&self, id: &SandboxId) -> Result<()>;
    async fn status(&self, id: &SandboxId) -> Result<SandboxStatus>;
    /// What runs the sandbox, as far as it exists. Missing pieces are facts without a value.
    async fn inspect(&self, id: &SandboxId) -> Result<Inspection>;
    /// The reach in force, which the last start from stopped applied and sleep keeps. `None`
    /// when the sandbox has none.
    async fn reach(&self, id: &SandboxId) -> Result<Option<Reached>>;
    /// Where its connector reaches the sandbox's private ports, `ports` being every one of them,
    /// with what those ports need to answer there made. The same address every time until the
    /// sandbox is deleted, asleep or awake.
    async fn private_address(&self, id: &SandboxId, ports: &[Port]) -> Result<Ipv4Addr>;
}
