use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::lock::{Mutex as AsyncMutex, OwnedMutexGuard};
use tracing::{info, warn};

use super::sandboxes::refused;
use super::{SandboxView, Sandboxes};
use crate::domain::{
    Admin, Audience, Email, Exposure, Exposures, Handle, Hostname, HostnamePreview,
    HostnameTemplates, Origin, Port, Sandbox, SandboxId, SandboxName, TemplateInput, Tunnel,
    TunnelPhase, TunnelRef, User, random_draw,
};
use crate::ports::{Allowed, Ingress, Tunnels};
use crate::{Error, Result};

/// How many times a change the store refuses with `Conflict` is drawn again and tried.
const TRIES: usize = 3;

const GROUPS_NEED_LOGIN_METHODS: &str =
    "[tunnel] access.allowed_identity_providers is needed for groups";

/// How a port is exposed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExposeHow {
    /// At a public hostname drawn for it.
    Hostname { origin: Origin, audience: Audience },
    /// At the sandbox's private address.
    Private,
}

/// A lock per sandbox, which each change to its exposures holds from reading them to its end, so
/// that two at once never lose one. Each stays once made.
#[derive(Clone, Default)]
pub(super) struct ExposureLocks(Arc<Mutex<HashMap<SandboxId, Arc<AsyncMutex<()>>>>>);

/// A sandbox's exposures, held for one change.
pub(super) type Held = OwnedMutexGuard<()>;

impl ExposureLocks {
    async fn hold(&self, id: &SandboxId) -> Held {
        let lock = {
            let mut locks = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(locks.entry(id.clone()).or_default())
        };
        lock.lock_owned().await
    }
}

impl Sandboxes {
    /// Exposes the port within the public settings and sets it up on the sandbox's tunnel. A
    /// failure on the tunnel leaves it `pending`, which the next expose or unexpose on the
    /// sandbox, or the server's next start, finishes.
    pub async fn expose(
        &self,
        owner: &User,
        name: &SandboxName,
        port: Port,
        how: ExposeHow,
    ) -> Result<SandboxView> {
        let exposed = async {
            let public = self.settings.public().await?;
            if !public.enabled {
                return Err(Error::Invalid(
                    "this Corral does not expose sandboxes".to_owned(),
                ));
            }
            let tunnels = self
                .tunnels
                .as_deref()
                .ok_or_else(|| Error::Invalid("this Corral has no tunnel".to_owned()))?;
            let (_held, mut sandbox) = self.hold_named(owner, name).await?;
            if deleting(&sandbox.exposures) {
                self.settle(&mut sandbox, owner).await?;
            }
            sandbox
                .exposures
                .check(port, matches!(how, ExposeHow::Hostname { .. }))?;
            if let ExposeHow::Hostname { audience, .. } = &how {
                self.check_audience(tunnels, owner, audience).await?;
            }
            let templates = owner
                .hostname_templates
                .as_ref()
                .unwrap_or(&public.templates);
            let mut tries = 0;
            loop {
                let exposure = match &how {
                    ExposeHow::Hostname { origin, audience } => Exposure::Hostname {
                        port,
                        origin: *origin,
                        audience: audience.clone(),
                        hostname: self
                            .draw_hostname(templates, owner, name, port, tunnels.domain())
                            .await?,
                        pending: true,
                        audience_pending: false,
                        removing: false,
                    },
                    ExposeHow::Private => Exposure::Private {
                        port,
                        pending: true,
                        removing: false,
                    },
                };
                let mut exposures = sandbox.exposures.clone();
                exposures.expose(exposure)?;
                tries += 1;
                let max = Some(public.max_per_member);
                match self.repo.set_exposures(&sandbox.id, &exposures, max).await {
                    Err(Error::Conflict(_)) if tries < TRIES => {}
                    stored => {
                        stored?;
                        sandbox.exposures = exposures;
                        break;
                    }
                }
            }
            info!(sandbox = %sandbox.id.0, %port, "exposed a sandbox's port");
            self.settle(&mut sandbox, owner).await
        };
        exposed.await.inspect_err(refused("expose", owner))?;
        self.get(owner, name).await
    }

    /// Takes the port off the sandbox's tunnel, and the tunnel down with its last exposure. The
    /// removal is stored before any call to the tunnel, so one that fails part way is finished
    /// by the next settle.
    pub async fn unexpose(
        &self,
        owner: &User,
        name: &SandboxName,
        port: Port,
    ) -> Result<SandboxView> {
        let unexposed = async {
            let (_held, mut sandbox) = self.hold_named(owner, name).await?;
            let mut exposures = sandbox.exposures.clone();
            let removed = exposures
                .ports
                .iter_mut()
                .find(|exposure| exposure.port() == port)
                .ok_or_else(|| Error::NotFound(format!("exposed port {port}")))?;
            removed.mark_removing();
            let hostname = matches!(removed, Exposure::Hostname { .. });
            exposures.ingress_pending |= hostname && exposures.tunnel.is_some();
            self.keep_exposures(&mut sandbox, exposures).await?;
            info!(sandbox = %sandbox.id.0, %port, "unexposed a sandbox's port");
            self.settle(&mut sandbox, owner).await
        };
        unexposed.await.inspect_err(refused("unexpose", owner))?;
        self.get(owner, name).await
    }

    /// Changes who may open the port's public hostname, in place. The new audience is stored
    /// `audience_pending` before the tunnel is told, so the hostname keeps answering under the
    /// one before until the next settle publishes it.
    pub async fn set_audience(
        &self,
        owner: &User,
        name: &SandboxName,
        port: Port,
        audience: Audience,
    ) -> Result<SandboxView> {
        let changed = async {
            let tunnels = self
                .tunnels
                .as_deref()
                .ok_or_else(|| Error::Invalid("this Corral has no tunnel".to_owned()))?;
            let (_held, mut sandbox) = self.hold_named(owner, name).await?;
            let mut exposures = sandbox.exposures.clone();
            let exposure = exposures
                .ports
                .iter_mut()
                .find(|exposure| exposure.port() == port && !exposure.removing())
                .ok_or_else(|| Error::NotFound(format!("exposed port {port}")))?;
            let Exposure::Hostname {
                audience: stored,
                audience_pending,
                ..
            } = exposure
            else {
                return Err(Error::Invalid(
                    "a private address has no audience".to_owned(),
                ));
            };
            self.check_audience(tunnels, owner, &audience).await?;
            *stored = audience;
            *audience_pending = true;
            self.keep_exposures(&mut sandbox, exposures).await?;
            info!(sandbox = %sandbox.id.0, %port, "changed the audience of a sandbox's port");
            self.settle(&mut sandbox, owner).await
        };
        changed.await.inspect_err(refused("set audience", owner))?;
        self.get(owner, name).await
    }

    /// Takes the tunnel of the sandbox, whose exposures the caller holds, down with what it
    /// publishes and routes, before the sandbox goes.
    pub(super) async fn take_tunnel_down(&self, sandbox: &mut Sandbox) -> Result<()> {
        let mut exposures = sandbox.exposures.clone();
        let Some(tunnel) = &mut exposures.tunnel else {
            return Ok(());
        };
        tunnel.phase = TunnelPhase::Deleting;
        let owner = self.owner_of(sandbox).await?;
        self.keep_exposures(sandbox, exposures).await?;
        self.settle(sandbox, &owner).await
    }

    /// What each template would give `user` on its own for port 8080 of a sandbox named `main`
    /// under the tunnel's domain.
    pub fn preview_hostnames(
        &self,
        _: &Admin,
        user: Handle,
        templates: &[String],
    ) -> Result<Vec<HostnamePreview>> {
        let tunnels = self
            .tunnels
            .as_deref()
            .ok_or_else(|| Error::Conflict("this Corral has no tunnel".to_owned()))?;
        let input = TemplateInput {
            user,
            sandbox: SandboxName::parse("main")?,
            port: 8080,
            domain: tunnels.domain().to_owned(),
        };
        HostnameTemplates::preview(templates, &input)
    }

    /// Settles every sandbox with an exposure or an ingress still pending, an exposure still being
    /// removed, or a tunnel still being deleted, as after a restart in the middle of any of them.
    /// It publishes every published hostname again too, under its audience as stored, so its
    /// Access application follows the tunnel's config as it is now, whatever changed it since.
    pub async fn settle_all(&self) {
        if self.tunnels.is_none() {
            return;
        }
        let sandboxes = match self.repo.list_all().await {
            Ok(sandboxes) => sandboxes,
            Err(error) => {
                warn!(%error, "listing the sandboxes to settle their exposures failed");
                return;
            }
        };
        let mut published_again = 0;
        for listed in sandboxes.iter().filter(|sandbox| {
            unsettled(&sandbox.exposures) || sandbox.exposures.ports.iter().any(published)
        }) {
            let settled = async {
                let Some((_held, mut sandbox)) = self.hold_exposures(listed).await? else {
                    return Ok(0);
                };
                let mut again = 0;
                if !deleting(&sandbox.exposures) {
                    let mut exposures = sandbox.exposures.clone();
                    for exposure in &mut exposures.ports {
                        if published(exposure)
                            && let Exposure::Hostname {
                                audience_pending, ..
                            } = exposure
                        {
                            *audience_pending = true;
                            again += 1;
                        }
                    }
                    if again > 0 {
                        self.keep_exposures(&mut sandbox, exposures).await?;
                    }
                }
                let owner = self.owner_of(&sandbox).await?;
                self.settle(&mut sandbox, &owner).await.map(|()| again)
            };
            match settled.await {
                Ok(again) => {
                    published_again += again;
                    info!(sandbox = %listed.id.0, "settled a sandbox's exposures");
                }
                Err(error) => {
                    warn!(sandbox = %listed.id.0, %error, "settling a sandbox's exposures failed");
                }
            }
        }
        info!(
            hostnames = published_again,
            "published the public hostnames again"
        );
    }

    /// The sandbox as stored once this holds its exposures, with the hold, or None once it is
    /// gone. Each change to a sandbox's exposures reads them here and keeps the hold to its end.
    pub(super) async fn hold_exposures(
        &self,
        sandbox: &Sandbox,
    ) -> Result<Option<(Held, Sandbox)>> {
        let held = self.exposure_locks.hold(&sandbox.id).await;
        let stored = self.repo.by_name(sandbox.owner, &sandbox.name).await?;
        Ok(stored
            .filter(|stored| stored.id == sandbox.id)
            .map(|stored| (held, stored)))
    }

    async fn hold_named(&self, owner: &User, name: &SandboxName) -> Result<(Held, Sandbox)> {
        let found = self.find(owner, name).await?;
        self.hold_exposures(&found)
            .await?
            .ok_or_else(|| Error::NotFound(format!("sandbox {name}")))
    }

    /// Drives the sandbox's stored exposures to its tunnel. Each step starts from what is
    /// stored, so running it again finishes one that failed part way.
    async fn settle(&self, sandbox: &mut Sandbox, owner: &User) -> Result<()> {
        let Some(tunnels) = self.tunnels.as_deref() else {
            return Ok(());
        };
        let ports = &sandbox.exposures.ports;
        if !ports.is_empty() && ports.iter().all(Exposure::removing) {
            let mut exposures = sandbox.exposures.clone();
            match &mut exposures.tunnel {
                Some(tunnel) => tunnel.phase = TunnelPhase::Deleting,
                None => exposures.ports.clear(),
            }
            self.keep_exposures(sandbox, exposures).await?;
        }
        match sandbox.exposures.tunnel.clone() {
            Some(tunnel) if tunnel.phase == TunnelPhase::Deleting => {
                self.tear_down(tunnels, sandbox, owner, tunnel).await
            }
            _ if sandbox.exposures.ports.is_empty() => Ok(()),
            existing => {
                let tunnel = match existing {
                    Some(tunnel) => tunnel.r#ref,
                    None => self.create_tunnel(tunnels, sandbox, owner).await?,
                };
                let published = self.publish(tunnels, sandbox, owner, &tunnel).await;
                let removed = self.finish_removals(tunnels, sandbox, &tunnel).await;
                self.route(tunnels, sandbox, &tunnel).await?;
                published.and(removed)
            }
        }
    }

    async fn create_tunnel(
        &self,
        tunnels: &dyn Tunnels,
        sandbox: &mut Sandbox,
        owner: &User,
    ) -> Result<TunnelRef> {
        let (tunnel, token) = tunnels.create(&format!("corral-{}", sandbox.id.0)).await?;
        let kept = self.setup.keep_secret(owner.id, token.expose()).await?;
        let mut exposures = sandbox.exposures.clone();
        exposures.tunnel = Some(Tunnel {
            r#ref: tunnel.clone(),
            token: kept,
            phase: TunnelPhase::Live,
        });
        if let Err(error) = self.keep_exposures(sandbox, exposures).await {
            let _ = self.setup.forget_secret(owner.id, kept).await;
            return Err(error);
        }
        info!(sandbox = %sandbox.id.0, "created a sandbox's tunnel");
        Ok(tunnel)
    }

    /// Publishes each public hostname that is pending or whose audience is, then sets the ingress
    /// to every published one when that set changed or the ingress is pending. A hostname that
    /// fails to publish stays as it was, out of the ingress when it is new and in it under its
    /// audience before when only that changed, without holding up the others, and its failure is
    /// answered once the rest is done.
    async fn publish(
        &self,
        tunnels: &dyn Tunnels,
        sandbox: &mut Sandbox,
        owner: &User,
        tunnel: &TunnelRef,
    ) -> Result<()> {
        let mut done = Vec::new();
        let mut joined = false;
        let mut failed = None;
        for exposure in &sandbox.exposures.ports {
            let Exposure::Hostname {
                port,
                hostname,
                audience,
                pending,
                audience_pending,
                removing: false,
                ..
            } = exposure
            else {
                continue;
            };
            if !pending && !audience_pending {
                continue;
            }
            let published_one = async {
                let allowed = self.allowed(owner, audience).await?;
                tunnels.publish(tunnel, hostname, &allowed).await
            };
            match published_one.await {
                Ok(()) => {
                    done.push(*port);
                    joined |= *pending;
                }
                Err(error) => {
                    failed.get_or_insert(error);
                }
            }
        }
        if !done.is_empty() || sandbox.exposures.ingress_pending {
            let mut exposures = sandbox.exposures.clone();
            for exposure in &mut exposures.ports {
                if let Exposure::Hostname {
                    port,
                    pending,
                    audience_pending,
                    ..
                } = exposure
                    && done.contains(port)
                {
                    *pending = false;
                    *audience_pending = false;
                }
            }
            if joined || exposures.ingress_pending {
                tunnels.set_ingress(tunnel, &ingress(&exposures)).await?;
                exposures.ingress_version += 1;
                exposures.ingress_pending = false;
            }
            self.keep_exposures(sandbox, exposures).await?;
        }
        failed.map_or(Ok(()), Err)
    }

    /// Unpublishes each public hostname being removed once the ingress without it is sent, and
    /// drops it and each private port being removed, giving the engine the private ports left, or
    /// unrouting the private address with the last private port.
    async fn finish_removals(
        &self,
        tunnels: &dyn Tunnels,
        sandbox: &mut Sandbox,
        tunnel: &TunnelRef,
    ) -> Result<()> {
        let exposures = &sandbox.exposures;
        if !exposures.ports.iter().any(Exposure::removing) {
            return Ok(());
        }
        let mut kept = Exposures {
            ports: Vec::new(),
            ..exposures.clone()
        };
        let mut private_went = false;
        for exposure in &exposures.ports {
            match exposure {
                Exposure::Hostname {
                    hostname,
                    removing: true,
                    ..
                } if !exposures.ingress_pending => tunnels.unpublish(tunnel, hostname).await?,
                Exposure::Private { removing: true, .. } => private_went = true,
                _ => kept.ports.push(exposure.clone()),
            }
        }
        let private_left = private_ports(&kept);
        if private_went && !private_left.is_empty() {
            self.engine
                .private_address(&sandbox.id, &private_left)
                .await?;
        } else if private_went && let Some(address) = kept.private_address.take() {
            tunnels.unroute(tunnel, address).await?;
        }
        self.keep_exposures(sandbox, kept).await
    }

    /// Asks the engine for the private address with every private port once one is pending,
    /// keeps it, and routes it unless a private port that is not pending says the route is there.
    async fn route(
        &self,
        tunnels: &dyn Tunnels,
        sandbox: &mut Sandbox,
        tunnel: &TunnelRef,
    ) -> Result<()> {
        if !private(&sandbox.exposures).any(Exposure::pending) {
            return Ok(());
        }
        let unrouted = private(&sandbox.exposures).all(Exposure::pending);
        let address = self
            .engine
            .private_address(&sandbox.id, &private_ports(&sandbox.exposures))
            .await?;
        if sandbox.exposures.private_address != Some(address) {
            let mut exposures = sandbox.exposures.clone();
            exposures.private_address = Some(address);
            self.keep_exposures(sandbox, exposures).await?;
        }
        if unrouted {
            tunnels.route(tunnel, address).await?;
        }
        let mut exposures = sandbox.exposures.clone();
        for exposure in &mut exposures.ports {
            if let Exposure::Private {
                pending,
                removing: false,
                ..
            } = exposure
            {
                *pending = false;
            }
        }
        self.keep_exposures(sandbox, exposures).await
    }

    /// Empties the ingress, so no public hostname is served while its Access application goes,
    /// then removes, in order, the public hostnames, the route and the tunnel, and leaves the
    /// sandbox exposing nothing before its token goes, so a failure after the delete leaves no
    /// tunnel to delete again.
    async fn tear_down(
        &self,
        tunnels: &dyn Tunnels,
        sandbox: &mut Sandbox,
        owner: &User,
        tunnel: Tunnel,
    ) -> Result<()> {
        let exposures = &sandbox.exposures;
        tunnels.set_ingress(&tunnel.r#ref, &[]).await?;
        for exposure in &exposures.ports {
            if let Exposure::Hostname { hostname, .. } = exposure {
                tunnels.unpublish(&tunnel.r#ref, hostname).await?;
            }
        }
        if let Some(address) = exposures.private_address {
            tunnels.unroute(&tunnel.r#ref, address).await?;
        }
        tunnels.delete(&tunnel.r#ref).await?;
        let cleared = Exposures {
            ingress_version: exposures.ingress_version,
            ..Exposures::default()
        };
        self.keep_exposures(sandbox, cleared).await?;
        info!(sandbox = %sandbox.id.0, "deleted a sandbox's tunnel");
        self.setup.forget_secret(owner.id, tunnel.token).await
    }

    async fn draw_hostname(
        &self,
        templates: &HostnameTemplates,
        owner: &User,
        sandbox: &SandboxName,
        port: Port,
        domain: &str,
    ) -> Result<Hostname> {
        let taken = self.repo.hostnames_taken().await?;
        let input = TemplateInput {
            user: owner.handle.clone(),
            sandbox: sandbox.clone(),
            port: port.number(),
            domain: domain.to_owned(),
        };
        let mut draw = random_draw;
        templates.render(&input, &mut draw, &|hostname| taken.contains(hostname))
    }

    async fn keep_exposures(&self, sandbox: &mut Sandbox, exposures: Exposures) -> Result<()> {
        self.repo
            .set_exposures(&sandbox.id, &exposures, None)
            .await?;
        sandbox.exposures = exposures;
        Ok(())
    }

    async fn owner_of(&self, sandbox: &Sandbox) -> Result<User> {
        self.users.get(sandbox.owner).await?.ok_or_else(|| {
            Error::internal("store", format!("sandbox {} has no owner", sandbox.id.0))
        })
    }

    /// Refuses, before anything is stored, an audience the tunnel could not let in as asked: an
    /// owner without an email address, groups the tunnel cannot read, or a member who is not one
    /// or has no email address.
    async fn check_audience(
        &self,
        tunnels: &dyn Tunnels,
        owner: &User,
        audience: &Audience,
    ) -> Result<()> {
        match audience {
            Audience::OnlyMe => owner_email(owner, "Only me").map(drop),
            Audience::People(share) => {
                owner_email(owner, "People")?;
                if !share.groups().is_empty() && !tunnels.takes_groups() {
                    return Err(Error::Invalid(GROUPS_NEED_LOGIN_METHODS.to_owned()));
                }
                for member in share.members() {
                    self.member_email(member).await?;
                }
                Ok(())
            }
            Audience::Anyone => Ok(()),
        }
    }

    /// Who the tunnel lets in at a hostname of `owner` open to `audience`: the owner by the email
    /// address of their account, with the share's email addresses, groups and members' email
    /// addresses for "People", each address once. A member who is gone, or whose account has no
    /// email address any more, is left out.
    async fn allowed(&self, owner: &User, audience: &Audience) -> Result<Allowed> {
        Ok(match audience {
            Audience::OnlyMe => Allowed::Owner(owner_email(owner, "Only me")?),
            Audience::People(share) => {
                let mut members = Vec::with_capacity(share.members().len());
                for member in share.members() {
                    match self.member_email(member).await {
                        Ok(email) => members.push(email),
                        Err(Error::Invalid(_)) => {}
                        Err(error) => return Err(error),
                    }
                }
                let mut emails = vec![owner_email(owner, "People")?];
                for email in share.emails().iter().cloned().chain(members) {
                    if !emails.contains(&email) {
                        emails.push(email);
                    }
                }
                Allowed::Some {
                    emails,
                    groups: share.groups().to_vec(),
                }
            }
            Audience::Anyone => Allowed::Everyone,
        })
    }

    /// The email address of the member called `handle`, refused when there is no such member or
    /// their account has none.
    async fn member_email(&self, handle: &Handle) -> Result<Email> {
        let member = self
            .users
            .by_handle(handle)
            .await?
            .ok_or_else(|| Error::Invalid(format!("no member is called {handle}")))?;
        member
            .email
            .as_deref()
            .map(Email::parse)
            .transpose()?
            .ok_or_else(|| {
                Error::Invalid(format!("{handle} has no email address on their account"))
            })
    }
}

/// The email address of the owner's account, which a hostname open to `audience`, "Only me" or
/// "People", lets in.
fn owner_email(owner: &User, audience: &str) -> Result<Email> {
    owner
        .email
        .as_deref()
        .map(Email::parse)
        .transpose()?
        .ok_or_else(|| {
            Error::Invalid(format!(
                "\"{audience}\" needs an email address on your account; this one has none"
            ))
        })
}

/// A public hostname set up on the tunnel and not being removed.
fn published(exposure: &Exposure) -> bool {
    matches!(
        exposure,
        Exposure::Hostname {
            pending: false,
            removing: false,
            ..
        }
    )
}

fn deleting(exposures: &Exposures) -> bool {
    exposures
        .tunnel
        .as_ref()
        .is_some_and(|tunnel| tunnel.phase == TunnelPhase::Deleting)
}

/// The private ports not being removed, in port order.
fn private(exposures: &Exposures) -> impl Iterator<Item = &Exposure> {
    exposures.ports.iter().filter(|exposure| {
        matches!(
            exposure,
            Exposure::Private {
                removing: false,
                ..
            }
        )
    })
}

fn private_ports(exposures: &Exposures) -> Vec<Port> {
    private(exposures).map(Exposure::port).collect()
}

fn unsettled(exposures: &Exposures) -> bool {
    deleting(exposures)
        || exposures.ingress_pending
        || exposures
            .ports
            .iter()
            .any(|exposure| exposure.pending() || exposure.removing())
}

/// Where the tunnel sends each published public hostname: the port on the sandbox's `localhost`.
/// A pending one is left out, since it may have its DNS record without its Access application,
/// and so is one being removed, before its Access application goes.
fn ingress(exposures: &Exposures) -> Vec<Ingress> {
    exposures
        .ports
        .iter()
        .filter_map(|exposure| match exposure {
            Exposure::Hostname {
                port,
                origin,
                hostname,
                pending: false,
                removing: false,
                ..
            } => {
                let (scheme, insecure) = match origin {
                    Origin::Http => ("http", false),
                    Origin::Https { insecure } => ("https", *insecure),
                };
                Some(Ingress {
                    hostname: hostname.clone(),
                    service: format!("{scheme}://localhost:{}", port.number()),
                    insecure,
                })
            }
            Exposure::Hostname { .. } | Exposure::Private { .. } => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;
    use std::net::Ipv4Addr;

    use chrono::Utc;
    use secrecy::ExposeSecret;

    use super::ExposeHow;
    use crate::app::{Configured, PublicChange};
    use crate::domain::{
        Admin, Audience, Email, Exposure, Exposures, GroupName, Handle, HomePath, Hostname,
        HostnameTemplates, Origin, Port, Role, Sandbox, SandboxId, SandboxStatus, Share,
        TunnelPhase, TunnelRef, User,
    };
    use crate::fakes::{
        AccessApplication, EngineCall, Logs, PROVIDER, TunnelCall, World, admin_proof, identity,
        sandbox_name,
    };
    use crate::ports::{
        Allowed, Ingress, Readiness, SANDBOX_FILE, SandboxRepo, SecretStore, Tunnels,
    };
    use crate::{Error, Result};

    const ONLY_ME: ExposeHow = ExposeHow::Hostname {
        origin: Origin::Http,
        audience: Audience::OnlyMe,
    };

    fn port(text: &str) -> Port {
        Port::parse(text).unwrap()
    }

    fn name(text: &str) -> Hostname {
        Hostname::parse(text).unwrap()
    }

    fn email(address: &str) -> Email {
        Email::parse(address).unwrap()
    }

    fn people(emails: &[&str], groups: &[&str], members: &[&str]) -> Audience {
        Audience::People(
            Share::new(
                emails.iter().map(|address| email(address)).collect(),
                groups
                    .iter()
                    .map(|group| GroupName::parse(group).unwrap())
                    .collect(),
                members
                    .iter()
                    .map(|member| Handle::parse(member).unwrap())
                    .collect(),
            )
            .unwrap(),
        )
    }

    /// Logged in as a member whose account has no email address.
    async fn without_email(w: &World, handle: &str) -> User {
        let identity = identity(handle, handle, Some(Role::Member));
        w.accounts
            .login(
                PROVIDER,
                crate::ports::Identity {
                    email: None,
                    ..identity
                },
            )
            .await
            .unwrap()
    }

    fn hostname_exposure(exposures: &Exposures, exposed: &str) -> Exposure {
        exposures
            .ports
            .iter()
            .find(|exposure| exposure.port() == port(exposed))
            .cloned()
            .unwrap()
    }

    fn refusal<T: Debug>(result: Result<T>) -> Error {
        result.unwrap_err()
    }

    fn rule<T: Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("{other:?}"),
        }
    }

    /// A world whose admin lets members expose ports.
    async fn exposing() -> (World, Admin) {
        let w = World::tunnelled();
        let root = admin_proof(&w.admin("root").await);
        let change = PublicChange {
            enabled: Some(true),
            ..PublicChange::default()
        };
        w.settings.set_public(&root, change).await.unwrap();
        (w, root)
    }

    async fn exposures(w: &World, owner: &User, sandbox: &Sandbox) -> Exposures {
        w.sandboxes
            .get(owner, &sandbox.name)
            .await
            .unwrap()
            .sandbox
            .exposures
    }

    fn tunnel_of(exposures: &Exposures) -> TunnelRef {
        exposures.tunnel.as_ref().unwrap().r#ref.clone()
    }

    fn rule_for(hostname: &Hostname, service: &str, insecure: bool) -> Ingress {
        Ingress {
            hostname: hostname.clone(),
            service: service.to_owned(),
            insecure,
        }
    }

    /// The calls made to the tunnels since `before` of them were.
    fn calls_since(w: &World, before: usize) -> Vec<TunnelCall> {
        w.tunnels.calls()[before..].to_vec()
    }

    /// Settles every sandbox as a start does once nothing is left to settle, which publishes the
    /// `published` hostnames again and makes no other call.
    async fn nothing_left_to_settle(w: &World, published: usize) {
        let calls = w.tunnels.calls().len();
        w.sandboxes.settle_all().await;
        let again = calls_since(w, calls);
        assert!(
            again.len() == published
                && again
                    .iter()
                    .all(|call| matches!(call, TunnelCall::Publish(..))),
            "{again:?}"
        );
    }

    /// The ports each ask of the engine for a private address gave, in order.
    fn private_asks(w: &World) -> Vec<(SandboxId, Vec<Port>)> {
        w.engine
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                EngineCall::PrivateAddress(id, ports) => Some((id, ports)),
                _ => None,
            })
            .collect()
    }

    fn hostname_at(exposures: &Exposures, exposed: &str) -> Hostname {
        match exposures
            .ports
            .iter()
            .find(|exposure| exposure.port() == port(exposed))
        {
            Some(Exposure::Hostname { hostname, .. }) => hostname.clone(),
            other => panic!("{other:?}"),
        }
    }

    /// The last ingress sent to the tunnels.
    fn last_ingress(w: &World) -> Vec<Ingress> {
        w.tunnels
            .calls()
            .into_iter()
            .rev()
            .find_map(|call| match call {
                TunnelCall::SetIngress(_, rules) => Some(rules),
                _ => None,
            })
            .unwrap()
    }

    /// What the sandbox's connector is told when it asks with the token of the sandbox's last
    /// boot: the tunnel's token, the private address and the ingress version.
    async fn told(w: &World, sandbox: &Sandbox) -> (Option<String>, Option<Ipv4Addr>, u64) {
        let files = w.engine.files_of(&sandbox.id).unwrap();
        let file = &files[&HomePath::parse(SANDBOX_FILE).unwrap()];
        let contents: serde_json::Value =
            serde_json::from_slice(file.content.expose_secret()).unwrap();
        let token = contents["token"].as_str().unwrap();
        let calling = w.sandboxes.authenticate(token).await.unwrap().unwrap();
        let state = w.sandboxes.connector_state(&calling).await.unwrap();
        (
            state.token.map(|token| token.expose().to_owned()),
            state.private_address,
            state.version,
        )
    }

    #[tokio::test]
    async fn a_hostname_is_exposed_through_the_tunnel_in_the_right_order() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        let main = w.sandbox(&adam, "main").await;
        let eves = w.sandbox(&eve, "main").await;

        let view = w
            .sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap();
        let exposed = &view.sandbox.exposures;
        let tunnel = tunnel_of(exposed);
        let adams = name("adam.corral.example");
        assert_eq!(
            exposed.ports,
            [Exposure::Hostname {
                port: port("8080/tcp"),
                origin: Origin::Http,
                audience: Audience::OnlyMe,
                hostname: adams.clone(),
                pending: false,
                audience_pending: false,
                removing: false,
            }]
        );
        assert_eq!(exposed.ingress_version, 1);
        assert_eq!(exposed.tunnel.as_ref().unwrap().phase, TunnelPhase::Live);
        let first = rule_for(&adams, "http://localhost:8080", false);
        assert_eq!(
            w.tunnels.calls(),
            [
                TunnelCall::Create(format!("corral-{}", main.id.0)),
                TunnelCall::Publish(
                    tunnel.clone(),
                    adams.clone(),
                    Allowed::Owner(Email::parse("adam@example.com").unwrap())
                ),
                TunnelCall::SetIngress(tunnel.clone(), vec![first.clone()]),
            ]
        );

        let before = w.tunnels.calls().len();
        let anyone = ExposeHow::Hostname {
            origin: Origin::Https { insecure: true },
            audience: Audience::Anyone,
        };
        let second = w
            .sandboxes
            .expose(&adam, &main.name, port("8443/tcp"), anyone)
            .await
            .unwrap()
            .sandbox
            .exposures;
        let Some(Exposure::Hostname { hostname, .. }) = second.ports.get(1) else {
            panic!("{second:?}");
        };
        let (random, rest) = hostname.as_str().split_once('-').unwrap();
        assert_eq!(
            (random.len(), rest),
            (16, "adam.corral.example"),
            "a member's second port gets the second template"
        );
        assert_eq!(second.ingress_version, 2);
        assert_eq!(
            calls_since(&w, before),
            [
                TunnelCall::Publish(tunnel.clone(), hostname.clone(), Allowed::Everyone),
                TunnelCall::SetIngress(
                    tunnel,
                    vec![first, rule_for(hostname, "https://localhost:8443", true)]
                ),
            ]
        );

        let theirs = w
            .sandboxes
            .expose(&eve, &eves.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap()
            .sandbox
            .exposures;
        assert!(
            matches!(&theirs.ports[0], Exposure::Hostname { hostname, .. }
                if hostname.as_str() == "eve.corral.example"),
            "{theirs:?}"
        );
        assert_ne!(tunnel_of(&theirs), tunnel_of(&second));
    }

    #[tokio::test]
    async fn a_members_own_templates_that_yield_no_free_name_are_refused_naming_them() {
        let (w, root) = exposing().await;
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        let by_sandbox =
            HostnameTemplates::new(vec!["{{ sandbox }}.{{ domain }}".to_owned()]).unwrap();
        let eve = w
            .settings
            .set_hostname_templates(&root, eve.id, Some(by_sandbox))
            .await
            .unwrap();
        let main = w.sandbox(&adam, "main").await;
        let eves = w.sandbox(&eve, "main").await;
        let adams = w
            .sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap();
        assert!(matches!(&adams.sandbox.exposures.ports[0],
            Exposure::Hostname { hostname, .. } if hostname.as_str() == "adam.corral.example"));

        let main_taken = w
            .sandboxes
            .expose(&eve, &eves.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap();
        assert!(matches!(&main_taken.sandbox.exposures.ports[0],
            Exposure::Hostname { hostname, .. } if hostname.as_str() == "main.corral.example"));
        assert_eq!(
            rule(
                w.sandboxes
                    .expose(&eve, &eves.name, port("3000/tcp"), ONLY_ME)
                    .await
            ),
            "no free hostname: tried main.corral.example"
        );
        assert_eq!(exposures(&w, &eve, &eves).await.ports.len(), 1);
    }

    #[tokio::test]
    async fn a_private_port_gets_the_engines_address_and_one_route() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        let dev = w.sandbox(&adam, "dev").await;
        let first = Ipv4Addr::new(10, 96, 0, 1);

        for exposed in ["5432/tcp", "53/udp"] {
            let exposures = w
                .sandboxes
                .expose(&adam, &main.name, port(exposed), ExposeHow::Private)
                .await
                .unwrap()
                .sandbox
                .exposures;
            assert_eq!(exposures.private_address, Some(first));
        }
        assert_eq!(
            private_asks(&w),
            [
                (main.id.clone(), vec![port("5432/tcp")]),
                (main.id.clone(), vec![port("53/udp"), port("5432/tcp")]),
            ],
            "the engine is asked with every private port each time they change"
        );
        let exposures = exposures(&w, &adam, &main).await;
        assert_eq!(
            exposures.ports,
            [
                Exposure::Private {
                    port: port("53/udp"),
                    pending: false,
                    removing: false,
                },
                Exposure::Private {
                    port: port("5432/tcp"),
                    pending: false,
                    removing: false,
                },
            ]
        );
        assert_eq!(exposures.ingress_version, 0);
        let tunnel = tunnel_of(&exposures);
        assert_eq!(
            w.tunnels.calls(),
            [
                TunnelCall::Create(format!("corral-{}", main.id.0)),
                TunnelCall::Route(tunnel, first),
            ]
        );

        let other = w
            .sandboxes
            .expose(&adam, &dev.name, port("5432/tcp"), ExposeHow::Private)
            .await
            .unwrap()
            .sandbox
            .exposures;
        assert_eq!(other.private_address, Some(Ipv4Addr::new(10, 96, 0, 2)));
    }

    #[tokio::test]
    async fn unexposing_a_private_port_asks_the_engine_for_the_rest_until_the_last_unroutes() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        w.sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap();
        for exposed in ["5432/tcp", "53/udp"] {
            w.sandboxes
                .expose(&adam, &main.name, port(exposed), ExposeHow::Private)
                .await
                .unwrap();
        }
        let before = exposures(&w, &adam, &main).await;
        let (tunnel, address) = (tunnel_of(&before), before.private_address.unwrap());
        let (calls, asks) = (w.tunnels.calls().len(), private_asks(&w).len());

        let one_left = w
            .sandboxes
            .unexpose(&adam, &main.name, port("53/udp"))
            .await
            .unwrap()
            .sandbox
            .exposures;
        assert_eq!(
            private_asks(&w)[asks..],
            [(main.id.clone(), vec![port("5432/tcp")])]
        );
        assert_eq!(calls_since(&w, calls), [], "the route stays");
        assert_eq!(one_left.private_address, Some(address));

        let asks = private_asks(&w).len();
        let none_left = w
            .sandboxes
            .unexpose(&adam, &main.name, port("5432/tcp"))
            .await
            .unwrap()
            .sandbox
            .exposures;
        assert_eq!(private_asks(&w).len(), asks);
        assert_eq!(
            calls_since(&w, calls),
            [TunnelCall::Unroute(tunnel.clone(), address)]
        );
        assert_eq!(none_left.private_address, None);

        let calls = w.tunnels.calls().len();
        let again = w
            .sandboxes
            .expose(&adam, &main.name, port("9000/udp"), ExposeHow::Private)
            .await
            .unwrap()
            .sandbox
            .exposures;
        assert_eq!(
            private_asks(&w)[asks..],
            [(main.id.clone(), vec![port("9000/udp")])]
        );
        assert_eq!(calls_since(&w, calls), [TunnelCall::Route(tunnel, address)]);
        assert_eq!(
            again.private_address,
            Some(address),
            "exposed again, it is at the same address"
        );
    }

    #[tokio::test]
    async fn the_last_unexposure_deletes_the_tunnel_in_order() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        w.sandboxes
            .expose(&adam, &main.name, port("5432/tcp"), ExposeHow::Private)
            .await
            .unwrap();
        for exposed in ["8080/tcp", "3000/tcp"] {
            w.sandboxes
                .expose(&adam, &main.name, port(exposed), ONLY_ME)
                .await
                .unwrap();
        }
        let before = exposures(&w, &adam, &main).await;
        let tunnel = tunnel_of(&before);
        let token = before.tunnel.as_ref().unwrap().token;
        let (web, docs) = (
            hostname_at(&before, "8080/tcp"),
            hostname_at(&before, "3000/tcp"),
        );
        let address = before.private_address.unwrap();

        let calls = w.tunnels.calls().len();
        let unexposed = w
            .sandboxes
            .unexpose(&adam, &main.name, port("3000/tcp"))
            .await
            .unwrap()
            .sandbox
            .exposures;
        assert_eq!(
            calls_since(&w, calls),
            [
                TunnelCall::SetIngress(
                    tunnel.clone(),
                    vec![rule_for(&web, "http://localhost:8080", false)]
                ),
                TunnelCall::Unpublish(tunnel.clone(), docs),
            ]
        );
        assert_eq!(unexposed.ingress_version, before.ingress_version + 1);

        let calls = w.tunnels.calls().len();
        let unrouted = w
            .sandboxes
            .unexpose(&adam, &main.name, port("5432/tcp"))
            .await
            .unwrap()
            .sandbox
            .exposures;
        assert_eq!(
            calls_since(&w, calls),
            [TunnelCall::Unroute(tunnel.clone(), address)],
            "the route goes with the last private port"
        );
        assert_eq!(unrouted.private_address, None);
        let calls = w.tunnels.calls().len();
        let last = w
            .sandboxes
            .unexpose(&adam, &main.name, port("8080/tcp"))
            .await
            .unwrap()
            .sandbox
            .exposures;
        assert_eq!(
            calls_since(&w, calls),
            [
                TunnelCall::SetIngress(tunnel.clone(), Vec::new()),
                TunnelCall::Unpublish(tunnel.clone(), web),
                TunnelCall::Delete(tunnel),
            ]
        );
        assert_eq!(
            last,
            Exposures {
                ingress_version: unexposed.ingress_version,
                ..Exposures::default()
            }
        );
        assert!(
            w.secrets.get(adam.id, &[token]).await.unwrap().is_empty(),
            "its token goes with it"
        );
        assert!(matches!(
            refusal(
                w.sandboxes
                    .unexpose(&adam, &main.name, port("8080/tcp"))
                    .await
            ),
            Error::NotFound(_)
        ));
    }

    #[tokio::test]
    async fn a_failed_api_call_leaves_a_pending_exposure_the_next_settle_finishes() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        let dev = w.sandbox(&adam, "dev").await;
        w.sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap();

        w.tunnels.fail_next_call();
        let failed = w
            .sandboxes
            .expose(&adam, &main.name, port("3000/tcp"), ONLY_ME)
            .await;
        assert!(matches!(failed, Err(Error::Internal { .. })), "{failed:?}");
        let left = exposures(&w, &adam, &main).await;
        assert!(left.ports[0].pending(), "{left:?}");
        assert!(!left.ports[1].pending(), "{left:?}");
        w.tunnels.fail_next_call();
        let failed = w
            .sandboxes
            .expose(&adam, &dev.name, port("8080/tcp"), ONLY_ME)
            .await;
        assert!(matches!(failed, Err(Error::Internal { .. })), "{failed:?}");
        assert_eq!(exposures(&w, &adam, &dev).await.tunnel, None);

        let calls = w.tunnels.calls().len();
        w.sandboxes.settle_all().await;
        let settled = exposures(&w, &adam, &main).await;
        assert!(!settled.ports.iter().any(Exposure::pending), "{settled:?}");
        let dev_settled = exposures(&w, &adam, &dev).await;
        assert!(!dev_settled.ports[0].pending(), "{dev_settled:?}");
        let creates: Vec<String> = w
            .tunnels
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                TunnelCall::Create(name) => Some(name),
                _ => None,
            })
            .collect();
        assert_eq!(
            creates,
            [
                format!("corral-{}", main.id.0),
                format!("corral-{}", dev.id.0),
                format!("corral-{}", dev.id.0),
            ],
            "the failed create is made again, and main's tunnel is not"
        );
        assert_eq!(
            calls_since(&w, calls)
                .iter()
                .filter(|call| matches!(call, TunnelCall::Publish(..)))
                .count(),
            3,
            "the two pending hostnames, and main's published one again"
        );
        assert_ne!(tunnel_of(&settled), tunnel_of(&dev_settled));
        nothing_left_to_settle(&w, 3).await;
    }

    #[tokio::test]
    async fn a_teardown_interrupted_after_the_tunnel_is_gone_finishes_on_the_next_settle() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        w.sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap();
        let mut stuck = exposures(&w, &adam, &main).await;
        let token = stuck.tunnel.as_ref().unwrap().token;
        w.tunnels.delete(&tunnel_of(&stuck)).await.unwrap();
        stuck.tunnel.as_mut().unwrap().phase = TunnelPhase::Deleting;
        w.sandbox_repo
            .set_exposures(&main.id, &stuck, None)
            .await
            .unwrap();

        let logs = Logs::capture();
        let calls = w.tunnels.calls().len();
        w.sandboxes.settle_all().await;
        assert_eq!(
            exposures(&w, &adam, &main).await,
            Exposures {
                ingress_version: stuck.ingress_version,
                ..Exposures::default()
            }
        );
        let lines = logs.lines();
        assert!(
            lines
                .iter()
                .any(|line| line.contains("settled a sandbox's exposures"))
                && !lines.iter().any(|line| line.contains(" WARN ")),
            "{lines:?}"
        );
        assert!(
            !calls_since(&w, calls)
                .iter()
                .any(|call| matches!(call, TunnelCall::Create(_))),
            "no tunnel is made again"
        );
        assert!(w.secrets.get(adam.id, &[token]).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_teardown_that_fails_after_the_delete_leaves_no_tunnel_to_delete() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        w.sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap();
        let before = exposures(&w, &adam, &main).await;

        w.secrets.fail_next_remove();
        let failed = w
            .sandboxes
            .unexpose(&adam, &main.name, port("8080/tcp"))
            .await;
        assert!(matches!(failed, Err(Error::Internal { .. })), "{failed:?}");
        assert_eq!(
            exposures(&w, &adam, &main).await,
            Exposures {
                ingress_version: before.ingress_version,
                ..Exposures::default()
            },
            "the store forgets the tunnel once it is deleted"
        );
        let calls = w.tunnels.calls().len();
        w.sandboxes.settle_all().await;
        assert_eq!(calls_since(&w, calls), [], "nothing is left to delete");
    }

    #[tokio::test]
    async fn settle_all_finishes_a_deleting_tunnel_after_a_restart() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        w.sandboxes
            .expose(&adam, &main.name, port("5432/tcp"), ExposeHow::Private)
            .await
            .unwrap();
        let before = exposures(&w, &adam, &main).await;
        let tunnel = tunnel_of(&before);
        let address = before.private_address.unwrap();

        w.tunnels.fail_next_call();
        let failed = w
            .sandboxes
            .unexpose(&adam, &main.name, port("5432/tcp"))
            .await;
        assert!(matches!(failed, Err(Error::Internal { .. })), "{failed:?}");
        let left = exposures(&w, &adam, &main).await;
        assert_eq!(left.tunnel.as_ref().unwrap().phase, TunnelPhase::Deleting);
        assert!(left.ports.iter().all(Exposure::removing), "{left:?}");

        let logs = Logs::capture();
        let calls = w.tunnels.calls().len();
        w.sandboxes.settle_all().await;
        assert_eq!(
            calls_since(&w, calls),
            [
                TunnelCall::SetIngress(tunnel.clone(), Vec::new()),
                TunnelCall::Unroute(tunnel.clone(), address),
                TunnelCall::Delete(tunnel),
            ]
        );
        assert_eq!(exposures(&w, &adam, &main).await, Exposures::default());
        assert!(
            logs.lines().contains(&format!(
                " INFO corral_core::app::exposing: settled a sandbox's exposures sandbox={}",
                main.id.0
            )),
            "{:?}",
            logs.lines()
        );
    }

    #[tokio::test]
    async fn deleting_a_sandbox_tears_its_tunnel_down() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        w.sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap();
        w.sandboxes
            .expose(&adam, &main.name, port("5432/tcp"), ExposeHow::Private)
            .await
            .unwrap();
        let before = exposures(&w, &adam, &main).await;
        let tunnel = tunnel_of(&before);
        let deleted = |w: &World| {
            w.engine
                .calls()
                .iter()
                .any(|call| matches!(call, EngineCall::Delete(_)))
        };

        w.tunnels.fail_next_call();
        let failed = w.sandboxes.delete(&adam, &main.name).await;
        assert!(matches!(failed, Err(Error::Internal { .. })), "{failed:?}");
        assert!(
            !deleted(&w),
            "the engine keeps a sandbox whose tunnel is up"
        );

        let calls = w.tunnels.calls().len();
        w.sandboxes.delete(&adam, &main.name).await.unwrap();
        let Some(Exposure::Hostname { hostname, .. }) = before.ports.last() else {
            panic!("{before:?}");
        };
        assert_eq!(
            calls_since(&w, calls),
            [
                TunnelCall::SetIngress(tunnel.clone(), Vec::new()),
                TunnelCall::Unpublish(tunnel.clone(), hostname.clone()),
                TunnelCall::Unroute(tunnel.clone(), before.private_address.unwrap()),
                TunnelCall::Delete(tunnel),
            ]
        );
        assert!(deleted(&w));
    }

    #[tokio::test]
    async fn sleep_and_wake_make_no_tunnel_call_and_keep_the_names() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        w.sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap();
        w.sandboxes
            .expose(&adam, &main.name, port("5432/tcp"), ExposeHow::Private)
            .await
            .unwrap();
        let before = exposures(&w, &adam, &main).await;
        let connected = told(&w, &main).await;
        assert!(
            connected.0.is_some() && connected.1.is_some(),
            "{connected:?}"
        );
        let calls = w.tunnels.calls().len();

        w.sandboxes.stop(&adam, &main.name).await.unwrap();
        let asleep = w.sandboxes.get(&adam, &main.name).await.unwrap();
        assert_eq!(asleep.status, SandboxStatus::Sleeping);
        assert_eq!(asleep.sandbox.exposures, before);
        assert!(matches!(
            w.sandboxes.wake(&adam, &main.name).await,
            Ok(Readiness::Ready)
        ));
        assert!(
            matches!(w.engine.calls().last(), Some(EngineCall::Start { spec: Some(spec), .. })
                if spec.connector),
            "it wakes with its connector"
        );
        assert_eq!(exposures(&w, &adam, &main).await, before);
        assert_eq!(
            told(&w, &main).await,
            connected,
            "the woken connector runs the same tunnel at the same private address"
        );
        w.sandboxes.restart(&adam, &main.name).await.unwrap();
        assert_eq!(told(&w, &main).await, connected);
        assert_eq!(calls_since(&w, calls), []);
    }

    #[tokio::test]
    async fn deleting_an_account_tears_down_the_tunnel_of_each_of_its_sandboxes() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        let dev = w.sandbox(&adam, "dev").await;
        w.sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap();
        w.sandboxes
            .expose(&adam, &dev.name, port("5432/tcp"), ExposeHow::Private)
            .await
            .unwrap();
        let (mains, devs) = (
            exposures(&w, &adam, &main).await,
            exposures(&w, &adam, &dev).await,
        );
        let tokens = [&mains, &devs].map(|exposures| exposures.tunnel.as_ref().unwrap().token);

        let calls = w.tunnels.calls().len();
        w.accounts.delete_self(adam.id).await.unwrap();
        let (main_tunnel, dev_tunnel) = (tunnel_of(&mains), tunnel_of(&devs));
        assert_eq!(
            calls_since(&w, calls),
            [
                TunnelCall::SetIngress(main_tunnel.clone(), Vec::new()),
                TunnelCall::Unpublish(main_tunnel.clone(), hostname_at(&mains, "8080/tcp")),
                TunnelCall::Delete(main_tunnel),
                TunnelCall::SetIngress(dev_tunnel.clone(), Vec::new()),
                TunnelCall::Unroute(dev_tunnel.clone(), devs.private_address.unwrap()),
                TunnelCall::Delete(dev_tunnel),
            ]
        );
        assert!(w.secrets.get(adam.id, &tokens).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_due_deletion_tears_the_tunnel_down() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        w.sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap();
        let before = exposures(&w, &adam, &main).await;
        let tunnel = tunnel_of(&before);
        let at = Utc::now();
        w.sandbox_repo
            .set_delete_at(&main.id, Some(at))
            .await
            .unwrap();

        let calls = w.tunnels.calls().len();
        let swept = w.sandboxes.delete_due(at).await.unwrap();
        assert!(
            matches!(swept.as_slice(), [(sandbox, Ok(()))] if sandbox.id == main.id),
            "{swept:?}"
        );
        assert_eq!(
            calls_since(&w, calls),
            [
                TunnelCall::SetIngress(tunnel.clone(), Vec::new()),
                TunnelCall::Unpublish(tunnel.clone(), hostname_at(&before, "8080/tcp")),
                TunnelCall::Delete(tunnel),
            ]
        );
    }

    #[tokio::test]
    async fn two_exposes_on_one_sandbox_at_once_keep_both() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;

        let (web, docs) = tokio::join!(
            w.sandboxes
                .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME),
            w.sandboxes
                .expose(&adam, &main.name, port("3000/tcp"), ONLY_ME),
        );
        web.unwrap();
        docs.unwrap();
        let exposed = exposures(&w, &adam, &main).await;
        let ports: Vec<Port> = exposed.ports.iter().map(Exposure::port).collect();
        assert_eq!(ports, [port("3000/tcp"), port("8080/tcp")]);
        assert!(!exposed.ports.iter().any(Exposure::pending), "{exposed:?}");
        let rule = |number: u16| {
            let hostname = hostname_at(&exposed, &format!("{number}/tcp"));
            rule_for(&hostname, &format!("http://localhost:{number}"), false)
        };
        assert_eq!(last_ingress(&w), [rule(3000), rule(8080)]);
        let creates = w
            .tunnels
            .calls()
            .iter()
            .filter(|call| matches!(call, TunnelCall::Create(_)))
            .count();
        assert_eq!(creates, 1, "one tunnel is made for the sandbox");
    }

    #[tokio::test]
    async fn a_failed_ingress_update_is_sent_again_by_the_next_settle() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        for exposed in ["8080/tcp", "3000/tcp"] {
            w.sandboxes
                .expose(&adam, &main.name, port(exposed), ONLY_ME)
                .await
                .unwrap();
        }
        let before = exposures(&w, &adam, &main).await;
        let tunnel = tunnel_of(&before);
        let docs = hostname_at(&before, "3000/tcp");
        let kept = hostname_at(&before, "8080/tcp");
        let web = rule_for(&kept, "http://localhost:8080", false);

        w.tunnels.fail_next_ingress();
        let failed = w
            .sandboxes
            .unexpose(&adam, &main.name, port("3000/tcp"))
            .await;
        assert!(matches!(failed, Err(Error::Internal { .. })), "{failed:?}");

        let calls = w.tunnels.calls().len();
        w.sandboxes.settle_all().await;
        assert_eq!(
            calls_since(&w, calls),
            [
                TunnelCall::Publish(
                    tunnel.clone(),
                    kept,
                    Allowed::Owner(email("adam@example.com"))
                ),
                TunnelCall::SetIngress(tunnel.clone(), vec![web]),
                TunnelCall::Unpublish(tunnel, docs),
            ],
            "the hostname is unpublished once the ingress without it is sent"
        );
        assert_eq!(
            exposures(&w, &adam, &main).await.ingress_version,
            before.ingress_version + 1
        );
        nothing_left_to_settle(&w, 1).await;
    }

    #[tokio::test]
    async fn a_failed_unpublish_is_finished_by_the_next_settle() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        for exposed in ["8080/tcp", "3000/tcp"] {
            w.sandboxes
                .expose(&adam, &main.name, port(exposed), ONLY_ME)
                .await
                .unwrap();
        }
        let before = exposures(&w, &adam, &main).await;
        let tunnel = tunnel_of(&before);
        let docs = hostname_at(&before, "3000/tcp");
        let kept = hostname_at(&before, "8080/tcp");
        let web = rule_for(&kept, "http://localhost:8080", false);

        w.tunnels.fail_next_unpublish();
        let calls = w.tunnels.calls().len();
        let failed = w
            .sandboxes
            .unexpose(&adam, &main.name, port("3000/tcp"))
            .await;
        assert!(matches!(failed, Err(Error::Internal { .. })), "{failed:?}");
        assert_eq!(
            calls_since(&w, calls),
            [
                TunnelCall::SetIngress(tunnel.clone(), vec![web]),
                TunnelCall::Unpublish(tunnel.clone(), docs.clone()),
            ],
            "the hostname leaves the ingress before its Access application goes"
        );
        let left = exposures(&w, &adam, &main).await;
        let removing: Vec<(Port, bool)> = left
            .ports
            .iter()
            .map(|exposure| (exposure.port(), exposure.removing()))
            .collect();
        assert_eq!(
            removing,
            [(port("3000/tcp"), true), (port("8080/tcp"), false)]
        );
        let taken = w.sandbox_repo.hostnames_taken().await.unwrap();
        assert!(taken.contains(&docs), "it is taken until it is gone");

        let calls = w.tunnels.calls().len();
        w.sandboxes.settle_all().await;
        assert_eq!(
            calls_since(&w, calls),
            [
                TunnelCall::Publish(
                    tunnel.clone(),
                    kept,
                    Allowed::Owner(email("adam@example.com"))
                ),
                TunnelCall::Unpublish(tunnel, docs.clone()),
            ]
        );
        let after = exposures(&w, &adam, &main).await;
        let ports: Vec<Port> = after.ports.iter().map(Exposure::port).collect();
        assert_eq!(ports, [port("8080/tcp")]);
        let taken = w.sandbox_repo.hostnames_taken().await.unwrap();
        assert!(!taken.contains(&docs), "{taken:?}");
        nothing_left_to_settle(&w, 1).await;
    }

    #[tokio::test]
    async fn a_hostname_that_failed_to_publish_stays_out_of_the_ingress() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        w.sandboxes
            .expose(&adam, &main.name, port("5432/tcp"), ExposeHow::Private)
            .await
            .unwrap();
        for exposed in ["3000/tcp", "8080/tcp"] {
            w.tunnels.fail_next_call();
            let failed = w
                .sandboxes
                .expose(&adam, &main.name, port(exposed), ONLY_ME)
                .await;
            assert!(matches!(failed, Err(Error::Internal { .. })), "{failed:?}");
        }
        let exposed = exposures(&w, &adam, &main).await;
        assert!(exposed.ports[0].pending(), "{exposed:?}");
        assert!(!exposed.ports[2].pending(), "{exposed:?}");
        assert_eq!(
            last_ingress(&w),
            [rule_for(
                &hostname_at(&exposed, "8080/tcp"),
                "http://localhost:8080",
                false
            )],
            "a public hostname whose Access may be missing is not served"
        );
    }

    #[tokio::test]
    async fn exposing_is_refused_with_the_rule_it_breaks() {
        let w = World::new();
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        let expose = async |w: &World, owner: &User, how: ExposeHow, exposed: &str| {
            w.sandboxes
                .expose(owner, &main.name, port(exposed), how)
                .await
        };
        assert_eq!(
            rule(expose(&w, &adam, ONLY_ME, "8080/tcp").await),
            "this Corral does not expose sandboxes"
        );
        let untunnelled = World::with_configured(Configured {
            public_enabled: Some(true),
            ..Configured::default()
        });
        let theirs = untunnelled.member("adam").await;
        untunnelled.sandbox(&theirs, "main").await;
        assert_eq!(
            rule(expose(&untunnelled, &theirs, ONLY_ME, "8080/tcp").await),
            "this Corral has no tunnel"
        );

        let (w, root) = exposing().await;
        let adam = w.member("adam").await;
        w.sandbox(&adam, "main").await;
        expose(&w, &adam, ONLY_ME, "8080/tcp").await.unwrap();
        for (how, exposed, sentence) in [
            (ONLY_ME, "8080/tcp", "port 8080/tcp is already exposed"),
            (
                ExposeHow::Private,
                "8080/tcp",
                "port 8080/tcp is already exposed",
            ),
            (ONLY_ME, "53/udp", "a public hostname needs a tcp port"),
        ] {
            assert_eq!(rule(expose(&w, &adam, how, exposed).await), sentence);
        }
        let bob = without_email(&w, "bob").await;
        w.sandbox(&bob, "main").await;
        assert_eq!(
            rule(expose(&w, &bob, ONLY_ME, "8080/tcp").await),
            "\"Only me\" needs an email address on your account; this one has none"
        );
        let shared = ExposeHow::Hostname {
            origin: Origin::Http,
            audience: people(&["eve@example.com"], &[], &[]),
        };
        assert_eq!(
            rule(expose(&w, &bob, shared, "8080/tcp").await),
            "\"People\" needs an email address on your account; this one has none"
        );
        let anyone = ExposeHow::Hostname {
            origin: Origin::Http,
            audience: Audience::Anyone,
        };
        expose(&w, &bob, anyone, "8080/tcp").await.unwrap();

        let two = PublicChange {
            enabled: Some(true),
            max_per_member: Some(2),
            ..PublicChange::default()
        };
        w.settings.set_public(&root, two).await.unwrap();
        expose(&w, &adam, ONLY_ME, "3000/tcp").await.unwrap();
        assert_eq!(
            refusal(expose(&w, &adam, ONLY_ME, "4000/tcp").await).to_string(),
            "limit reached: you already expose 2 ports, the most this Corral allows"
        );
        assert_eq!(
            exposures(&w, &adam, &main).await.ports.len(),
            2,
            "a refusal stores nothing"
        );
        let missing = w
            .sandboxes
            .expose(&adam, &sandbox_name("nope"), port("8080/tcp"), ONLY_ME)
            .await;
        assert!(matches!(missing, Err(Error::NotFound(_))), "{missing:?}");
    }

    #[tokio::test]
    async fn an_audience_changes_in_place_with_one_publish_each_time() {
        let (w, _) = exposing().await;
        w.tunnels.set_takes_groups(true);
        let adam = w.member("adam").await;
        w.member("eve").await;
        let main = w.sandbox(&adam, "main").await;
        let exposed = w
            .sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap()
            .sandbox
            .exposures;
        let (tunnel, web) = (tunnel_of(&exposed), hostname_at(&exposed, "8080/tcp"));
        let ingress = last_ingress(&w);
        let only_adam = Allowed::Owner(email("adam@example.com"));
        assert_eq!(
            w.tunnels.application(&web),
            Some(AccessApplication {
                id: "app-1".to_owned(),
                allowed: only_adam.clone(),
            })
        );
        let shared = Allowed::Some {
            emails: vec![
                email("adam@example.com"),
                email("bob@example.com"),
                email("eve@example.com"),
            ],
            groups: vec![GroupName::parse("family").unwrap()],
        };

        for (audience, allowed, application) in [
            (Audience::Anyone, Allowed::Everyone, None),
            (
                people(&["bob@example.com"], &["family"], &["eve"]),
                shared,
                Some("app-2"),
            ),
            (Audience::OnlyMe, only_adam, Some("app-2")),
        ] {
            let calls = w.tunnels.calls().len();
            let changed = w
                .sandboxes
                .set_audience(&adam, &main.name, port("8080/tcp"), audience.clone())
                .await
                .unwrap()
                .sandbox
                .exposures;
            assert_eq!(
                calls_since(&w, calls),
                [TunnelCall::Publish(
                    tunnel.clone(),
                    web.clone(),
                    allowed.clone()
                )],
                "{audience:?} is one publish, which keeps the record and the ingress"
            );
            assert_eq!(
                hostname_exposure(&changed, "8080/tcp"),
                Exposure::Hostname {
                    port: port("8080/tcp"),
                    origin: Origin::Http,
                    audience: audience.clone(),
                    hostname: web.clone(),
                    pending: false,
                    audience_pending: false,
                    removing: false,
                }
            );
            assert_eq!(changed.ingress_version, exposed.ingress_version);
            assert_eq!(
                w.tunnels.application(&web),
                application.map(|id| AccessApplication {
                    id: id.to_owned(),
                    allowed,
                }),
                "{audience:?}"
            );
        }
        assert_eq!(last_ingress(&w), ingress);
    }

    #[tokio::test]
    async fn an_audience_the_tunnel_cannot_let_in_is_refused_before_anything_is_stored() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        w.member("eve").await;
        without_email(&w, "bob").await;
        let main = w.sandbox(&adam, "main").await;
        for (exposed, how) in [("5432/tcp", ExposeHow::Private), ("8080/tcp", ONLY_ME)] {
            w.sandboxes
                .expose(&adam, &main.name, port(exposed), how)
                .await
                .unwrap();
        }
        let before = exposures(&w, &adam, &main).await;
        let calls = w.tunnels.calls().len();
        let set = async |exposed: &str, audience: Audience| {
            w.sandboxes
                .set_audience(&adam, &main.name, port(exposed), audience)
                .await
        };

        for (audience, sentence) in [
            (
                people(&[], &[], &["bob"]),
                "bob has no email address on their account",
            ),
            (
                people(&["bob@example.com"], &[], &["eve", "alice"]),
                "no member is called alice",
            ),
            (
                people(&[], &["family"], &[]),
                "[tunnel] access.allowed_identity_providers is needed for groups",
            ),
        ] {
            assert_eq!(rule(set("8080/tcp", audience.clone()).await), sentence);
            let first = ExposeHow::Hostname {
                origin: Origin::Http,
                audience,
            };
            let exposed = w
                .sandboxes
                .expose(&adam, &main.name, port("3000/tcp"), first)
                .await;
            assert_eq!(rule(exposed), sentence, "a first exposure is refused alike");
        }
        assert_eq!(
            rule(set("5432/tcp", Audience::Anyone).await),
            "a private address has no audience"
        );
        let missing = set("9000/tcp", Audience::Anyone).await;
        assert!(matches!(missing, Err(Error::NotFound(_))), "{missing:?}");
        assert_eq!(
            exposures(&w, &adam, &main).await,
            before,
            "a refusal stores nothing"
        );
        assert_eq!(calls_since(&w, calls), []);

        w.tunnels.set_takes_groups(true);
        set("8080/tcp", people(&[], &["family"], &[]))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_people_audience_lets_the_owner_in_once_and_the_members_by_their_email_addresses() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        let main = w.sandbox(&adam, "main").await;
        let shared = ExposeHow::Hostname {
            origin: Origin::Http,
            audience: people(
                &["adam@example.com", "bob@example.com"],
                &[],
                &["eve", "adam"],
            ),
        };
        let exposed = w
            .sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), shared)
            .await
            .unwrap()
            .sandbox
            .exposures;
        let (tunnel, web) = (tunnel_of(&exposed), hostname_at(&exposed, "8080/tcp"));
        let let_in = |emails: &[&str]| Allowed::Some {
            emails: emails.iter().map(|address| email(address)).collect(),
            groups: Vec::new(),
        };
        assert_eq!(
            w.tunnels.application(&web).unwrap().allowed,
            let_in(&["adam@example.com", "bob@example.com", "eve@example.com"])
        );

        w.accounts.delete_self(eve.id).await.unwrap();
        let calls = w.tunnels.calls().len();
        w.sandboxes.settle_all().await;
        assert_eq!(
            calls_since(&w, calls),
            [TunnelCall::Publish(
                tunnel,
                web.clone(),
                let_in(&["adam@example.com", "bob@example.com"])
            )],
            "a member is looked up each time the audience is published"
        );
    }

    #[tokio::test]
    async fn an_audience_change_that_fails_leaves_the_hostname_answering_under_the_one_before() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        let exposed = w
            .sandboxes
            .expose(&adam, &main.name, port("8080/tcp"), ONLY_ME)
            .await
            .unwrap()
            .sandbox
            .exposures;
        let (tunnel, web) = (tunnel_of(&exposed), hostname_at(&exposed, "8080/tcp"));
        let ingress = last_ingress(&w);

        w.tunnels.fail_next_call();
        let failed = w
            .sandboxes
            .set_audience(&adam, &main.name, port("8080/tcp"), Audience::Anyone)
            .await;
        assert!(matches!(failed, Err(Error::Internal { .. })), "{failed:?}");
        let left = exposures(&w, &adam, &main).await;
        assert_eq!(
            hostname_exposure(&left, "8080/tcp"),
            Exposure::Hostname {
                port: port("8080/tcp"),
                origin: Origin::Http,
                audience: Audience::Anyone,
                hostname: web.clone(),
                pending: false,
                audience_pending: true,
                removing: false,
            }
        );
        assert_eq!(last_ingress(&w), ingress, "the hostname still answers");
        assert_eq!(
            w.tunnels
                .application(&web)
                .map(|application| application.allowed),
            Some(Allowed::Owner(email("adam@example.com"))),
            "under the audience before"
        );

        let calls = w.tunnels.calls().len();
        w.sandboxes.settle_all().await;
        assert_eq!(
            calls_since(&w, calls),
            [TunnelCall::Publish(tunnel, web.clone(), Allowed::Everyone)]
        );
        let settled = exposures(&w, &adam, &main).await;
        assert!(
            matches!(
                hostname_exposure(&settled, "8080/tcp"),
                Exposure::Hostname {
                    audience: Audience::Anyone,
                    audience_pending: false,
                    ..
                }
            ),
            "{settled:?}"
        );
        assert_eq!(w.tunnels.application(&web), None);
    }

    #[tokio::test]
    async fn settle_all_publishes_each_published_hostname_again_under_its_audience() {
        let (w, _) = exposing().await;
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        let main = w.sandbox(&adam, "main").await;
        let eves = w.sandbox(&eve, "main").await;
        let anyone = ExposeHow::Hostname {
            origin: Origin::Http,
            audience: Audience::Anyone,
        };
        for (owner, sandbox, exposed, how) in [
            (&adam, &main, "8080/tcp", ONLY_ME),
            (&adam, &main, "3000/tcp", anyone),
            (&adam, &main, "5432/tcp", ExposeHow::Private),
            (&eve, &eves, "8080/tcp", ONLY_ME),
        ] {
            w.sandboxes
                .expose(owner, &sandbox.name, port(exposed), how)
                .await
                .unwrap();
        }
        let (mains, theirs) = (
            exposures(&w, &adam, &main).await,
            exposures(&w, &eve, &eves).await,
        );

        let logs = Logs::capture();
        for _ in 0..2 {
            let calls = w.tunnels.calls().len();
            w.sandboxes.settle_all().await;
            assert_eq!(
                calls_since(&w, calls),
                [
                    TunnelCall::Publish(
                        tunnel_of(&mains),
                        hostname_at(&mains, "3000/tcp"),
                        Allowed::Everyone
                    ),
                    TunnelCall::Publish(
                        tunnel_of(&mains),
                        hostname_at(&mains, "8080/tcp"),
                        Allowed::Owner(email("adam@example.com"))
                    ),
                    TunnelCall::Publish(
                        tunnel_of(&theirs),
                        hostname_at(&theirs, "8080/tcp"),
                        Allowed::Owner(email("eve@example.com"))
                    ),
                ],
                "the ingress, the route and the tunnels are left as they are"
            );
            assert_eq!(exposures(&w, &adam, &main).await, mains);
            assert_eq!(exposures(&w, &eve, &eves).await, theirs);
        }
        let published = " INFO corral_core::app::exposing: published the public hostnames again \
                         hostnames=3";
        let lines = logs.lines();
        assert_eq!(
            lines.iter().filter(|line| *line == published).count(),
            2,
            "{lines:?}"
        );
    }
}
