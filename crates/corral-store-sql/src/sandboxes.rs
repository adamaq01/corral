use std::net::Ipv4Addr;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use corral_core::domain::{
    Audience, Exposure, Exposures, Hostname, Origin, Port, ReachRequest, Repository, Sandbox,
    SandboxId, SandboxImage, SandboxName, SecretId, SizeKey, TokenHash, Tunnel, TunnelPhase,
    TunnelRef, UserId,
};
use corral_core::ports::{Changed, SandboxRepo, past_exposure_allowance, past_reach_allowance};
use corral_core::{Error, Result};
use uuid::Uuid;

use crate::Store;
use corral_sql::{db_error, on_pool, parsed, unique_as};

/// A query for whole sandboxes, one row per exposure of each, oldest first and in port order.
macro_rules! select {
    ($filter:literal) => {
        concat!(
            "select s.id, s.owner, s.name, s.image, s.size, s.created_at, s.started_at, \
             s.setup_changed_at, s.delete_at, s.repository_url, s.repository_branch, \
             s.reach_ports, s.reach_changed_at, s.reach_applied, s.connector_applied, \
             s.tunnel_id, s.tunnel_token_secret, s.tunnel_phase, s.private_address, \
             s.ingress_version, s.ingress_pending, e.port, e.protocol, e.kind, e.origin, \
             e.insecure, e.audience, e.hostname, e.pending, e.removing \
             from sandboxes s left join exposures e on e.sandbox_id = s.id ",
            $filter,
            " order by s.created_at, s.id, e.port, e.protocol"
        )
    };
}

/// Sets the columns of the sandbox `$1` that its exposures share.
const SET_EXPOSURE_COLUMNS: &str = "update sandboxes set tunnel_id = $2, tunnel_token_secret = $3, \
     tunnel_phase = $4, private_address = $5, ingress_version = $6, ingress_pending = $7 \
     where id = $1";

/// One exposure of the sandbox `$1`.
const INSERT_EXPOSURE: &str = "insert into exposures (sandbox_id, port, protocol, kind, origin, \
     insecure, audience, hostname, pending, removing) \
     values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)";

#[derive(sqlx::FromRow)]
struct SandboxRow {
    id: String,
    owner: Uuid,
    name: String,
    image: String,
    size: String,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    setup_changed_at: Option<DateTime<Utc>>,
    delete_at: Option<DateTime<Utc>>,
    repository_url: Option<String>,
    repository_branch: Option<String>,
    reach_ports: Option<String>,
    reach_changed_at: Option<DateTime<Utc>>,
    reach_applied: Option<String>,
    connector_applied: bool,
    tunnel_id: Option<String>,
    tunnel_token_secret: Option<Uuid>,
    tunnel_phase: Option<String>,
    private_address: Option<String>,
    ingress_version: i64,
    ingress_pending: bool,
    #[sqlx(flatten)]
    exposure: ExposureRow,
}

/// One exposure of the sandbox it is joined to, or none.
#[derive(Default, sqlx::FromRow)]
struct ExposureRow {
    port: Option<i32>,
    protocol: Option<String>,
    kind: Option<String>,
    origin: Option<String>,
    insecure: Option<bool>,
    audience: Option<String>,
    hostname: Option<String>,
    pending: Option<bool>,
    removing: Option<bool>,
}

impl TryFrom<SandboxRow> for Sandbox {
    type Error = Error;

    fn try_from(row: SandboxRow) -> Result<Self> {
        Ok(Self {
            id: SandboxId(row.id),
            owner: UserId(row.owner),
            name: parsed("sandbox name", SandboxName::parse(&row.name))?,
            image: parsed("image", SandboxImage::parse(&row.image))?,
            size: parsed("size key", SizeKey::parse(&row.size))?,
            created_at: row.created_at,
            started_at: row.started_at,
            setup_changed_at: row.setup_changed_at,
            delete_at: row.delete_at,
            repository: row
                .repository_url
                .map(|url| {
                    parsed(
                        "repository",
                        Repository::new(&url, row.repository_branch.as_deref()),
                    )
                })
                .transpose()?,
            reach: row.reach_ports.as_deref().map(stored_reach).transpose()?,
            reach_changed_at: row.reach_changed_at,
            reach_applied: row.reach_applied.as_deref().map(stored_reach).transpose()?,
            connector_applied: row.connector_applied,
            exposures: Exposures {
                tunnel: stored_tunnel(
                    row.tunnel_id,
                    row.tunnel_token_secret,
                    row.tunnel_phase.as_deref(),
                )?,
                private_address: row
                    .private_address
                    .map(|address| parsed("private address", address.parse()))
                    .transpose()?,
                ingress_version: parsed("ingress version", u64::try_from(row.ingress_version))?,
                ingress_pending: row.ingress_pending,
                ports: Vec::new(),
            },
        })
    }
}

/// The sandboxes of rows that `select!` reads, each with its exposures.
fn sandboxes(rows: Vec<SandboxRow>) -> Result<Vec<Sandbox>> {
    let mut sandboxes: Vec<Sandbox> = Vec::new();
    for mut row in rows {
        let exposure = std::mem::take(&mut row.exposure).into_exposure()?;
        if sandboxes.last().is_none_or(|last| last.id.0 != row.id) {
            sandboxes.push(Sandbox::try_from(row)?);
        }
        if let (Some(exposure), Some(sandbox)) = (exposure, sandboxes.last_mut()) {
            sandbox.exposures.ports.push(exposure);
        }
    }
    Ok(sandboxes)
}

fn stored_tunnel(
    id: Option<String>,
    token: Option<Uuid>,
    phase: Option<&str>,
) -> Result<Option<Tunnel>> {
    let phase = match phase {
        None => None,
        Some(LIVE) => Some(TunnelPhase::Live),
        Some(DELETING) => Some(TunnelPhase::Deleting),
        Some(other) => return Err(unreadable("tunnel phase", other)),
    };
    match (id, token, phase) {
        (None, None, None) => Ok(None),
        (Some(id), Some(token), Some(phase)) => Ok(Some(Tunnel {
            r#ref: TunnelRef { id },
            token: SecretId(token),
            phase,
        })),
        _ => Err(unreadable("tunnel", "only part of one")),
    }
}

const LIVE: &str = "live";
const DELETING: &str = "deleting";
const HOSTNAME: &str = "hostname";
const PRIVATE: &str = "private";
const HTTP: &str = "http";
const HTTPS: &str = "https";
const ONLY_ME: &str = "only-me";
const ANYONE: &str = "anyone";

fn unreadable(column: &str, value: &str) -> Error {
    Error::internal(format!("stored {column}"), format!("unreadable {value:?}"))
}

impl ExposureRow {
    fn into_exposure(self) -> Result<Option<Exposure>> {
        let (Some(number), Some(protocol), Some(kind), Some(pending), Some(removing)) = (
            self.port,
            self.protocol,
            self.kind,
            self.pending,
            self.removing,
        ) else {
            return Ok(None);
        };
        let port = parsed("exposed port", u16::try_from(number))?;
        let port = parsed("exposed port", Port::parse(&format!("{port}/{protocol}")))?;
        match kind.as_str() {
            PRIVATE => Ok(Some(Exposure::Private {
                port,
                pending,
                removing,
            })),
            HOSTNAME => {
                let origin = match (self.origin.as_deref(), self.insecure) {
                    (Some(HTTP), _) => Origin::Http,
                    (Some(HTTPS), Some(insecure)) => Origin::Https { insecure },
                    (origin, _) => return Err(unreadable("origin", origin.unwrap_or("none"))),
                };
                let audience = match self.audience.as_deref() {
                    Some(ONLY_ME) => Audience::OnlyMe,
                    Some(ANYONE) => Audience::Anyone,
                    other => return Err(unreadable("audience", other.unwrap_or("none"))),
                };
                let hostname = self
                    .hostname
                    .ok_or_else(|| unreadable("hostname", "none"))?;
                Ok(Some(Exposure::Hostname {
                    port,
                    origin,
                    audience,
                    hostname: parsed("hostname", Hostname::parse(&hostname))?,
                    pending,
                    removing,
                }))
            }
            other => Err(unreadable("exposure kind", other)),
        }
    }
}

/// An exposure as its row holds it.
struct ExposureColumns<'a> {
    port: i32,
    protocol: String,
    kind: &'static str,
    origin: Option<&'static str>,
    insecure: bool,
    audience: Option<&'static str>,
    hostname: Option<&'a str>,
    pending: bool,
    removing: bool,
}

impl<'a> ExposureColumns<'a> {
    fn of(exposure: &'a Exposure) -> Self {
        let port = exposure.port();
        let (number, protocol) = (i32::from(port.number()), port.protocol().to_string());
        match exposure {
            Exposure::Private {
                pending, removing, ..
            } => Self {
                port: number,
                protocol,
                kind: PRIVATE,
                origin: None,
                insecure: false,
                audience: None,
                hostname: None,
                pending: *pending,
                removing: *removing,
            },
            Exposure::Hostname {
                origin,
                audience,
                hostname,
                pending,
                removing,
                ..
            } => {
                let (origin, insecure) = match origin {
                    Origin::Http => (HTTP, false),
                    Origin::Https { insecure } => (HTTPS, *insecure),
                };
                Self {
                    port: number,
                    protocol,
                    kind: HOSTNAME,
                    origin: Some(origin),
                    insecure,
                    audience: Some(match audience {
                        Audience::OnlyMe => ONLY_ME,
                        Audience::Anyone => ANYONE,
                    }),
                    hostname: Some(hostname.as_str()),
                    pending: *pending,
                    removing: *removing,
                }
            }
        }
    }
}

/// Exposures as the sandbox's columns and its exposure rows hold them.
struct StoredExposures<'a> {
    tunnel_id: Option<&'a str>,
    tunnel_token_secret: Option<Uuid>,
    tunnel_phase: Option<&'static str>,
    private_address: Option<String>,
    ingress_version: i64,
    ingress_pending: bool,
    rows: Vec<ExposureColumns<'a>>,
}

impl<'a> StoredExposures<'a> {
    fn of(exposures: &'a Exposures) -> Result<Self> {
        let tunnel = exposures.tunnel.as_ref();
        Ok(Self {
            tunnel_id: tunnel.map(|tunnel| tunnel.r#ref.id.as_str()),
            tunnel_token_secret: tunnel.map(|tunnel| tunnel.token.0),
            tunnel_phase: tunnel.map(|tunnel| match tunnel.phase {
                TunnelPhase::Live => LIVE,
                TunnelPhase::Deleting => DELETING,
            }),
            private_address: exposures.private_address.map(|address| address.to_string()),
            ingress_version: i64::try_from(exposures.ingress_version)
                .map_err(|err| Error::internal("storing the ingress version", err))?,
            ingress_pending: exposures.ingress_pending,
            rows: exposures.ports.iter().map(ExposureColumns::of).collect(),
        })
    }
}

/// What `set_exposures` found inside its transaction.
enum Exposed {
    Kept,
    PastAllowance,
    Taken(String),
}

/// The ports as a JSON list of their text, such as `["8080/tcp"]`.
fn reach_ports(reach: &ReachRequest) -> String {
    let ports: Vec<String> = reach.ports().iter().map(ToString::to_string).collect();
    serde_json::Value::from(ports).to_string()
}

fn stored_reach(text: &str) -> Result<ReachRequest> {
    let ports: Vec<String> = parsed("reach", serde_json::from_str(text))?;
    let ports = ports
        .iter()
        .map(|port| parsed("reach", Port::parse(port)))
        .collect::<Result<_>>()?;
    parsed("reach", ReachRequest::new(ports))
}

impl Store {
    /// Keeps `stored` as the exposures of the sandbox `id` in one transaction, unless the
    /// allowance or another sandbox's hostname or address refuses them.
    async fn write_exposures(
        &self,
        id: &SandboxId,
        stored: &StoredExposures<'_>,
        max: Option<i64>,
    ) -> sqlx::Result<Exposed> {
        let count = i64::try_from(stored.rows.len()).unwrap_or(i64::MAX);
        on_pool!(self.pool, |pool| async {
            let mut tx = pool.begin().await?;
            // Writing the owner's row first serializes exposure changes for one owner, and on
            // SQLite takes the write lock before any read, so the checks below see every
            // committed exposure.
            sqlx::query(
                "update users set default_sandbox = default_sandbox \
                 where id = (select owner from sandboxes where id = $1)",
            )
            .bind(&id.0)
            .execute(&mut *tx)
            .await?;
            let owner: Option<Uuid> =
                sqlx::query_scalar("select owner from sandboxes where id = $1")
                    .bind(&id.0)
                    .fetch_optional(&mut *tx)
                    .await?;
            let Some(owner) = owner else {
                return Ok(Exposed::Kept);
            };
            if let Some(max) = max {
                let (before, elsewhere): (i64, i64) = sqlx::query_as(
                    "select (select count(*) from exposures where sandbox_id = $2), \
                     (select count(*) from exposures e join sandboxes s on s.id = e.sandbox_id \
                     where s.owner = $1 and s.id <> $2)",
                )
                .bind(owner)
                .bind(&id.0)
                .fetch_one(&mut *tx)
                .await?;
                if count > before && elsewhere + count > max {
                    return Ok(Exposed::PastAllowance);
                }
            }
            for hostname in stored.rows.iter().filter_map(|row| row.hostname) {
                let holders: i64 = sqlx::query_scalar(
                    "select count(*) from exposures where hostname = $1 and sandbox_id <> $2",
                )
                .bind(hostname)
                .bind(&id.0)
                .fetch_one(&mut *tx)
                .await?;
                if holders > 0 {
                    return Ok(Exposed::Taken(format!(
                        "hostname {hostname} is already taken"
                    )));
                }
            }
            if let Some(address) = &stored.private_address {
                let holders: i64 = sqlx::query_scalar(
                    "select count(*) from sandboxes where private_address = $1 and id <> $2",
                )
                .bind(address)
                .bind(&id.0)
                .fetch_one(&mut *tx)
                .await?;
                if holders > 0 {
                    return Ok(Exposed::Taken(format!(
                        "private address {address} is already taken"
                    )));
                }
            }
            sqlx::query(SET_EXPOSURE_COLUMNS)
                .bind(&id.0)
                .bind(stored.tunnel_id)
                .bind(stored.tunnel_token_secret)
                .bind(stored.tunnel_phase)
                .bind(&stored.private_address)
                .bind(stored.ingress_version)
                .bind(stored.ingress_pending)
                .execute(&mut *tx)
                .await?;
            sqlx::query("delete from exposures where sandbox_id = $1")
                .bind(&id.0)
                .execute(&mut *tx)
                .await?;
            for row in &stored.rows {
                sqlx::query(INSERT_EXPOSURE)
                    .bind(&id.0)
                    .bind(row.port)
                    .bind(&row.protocol)
                    .bind(row.kind)
                    .bind(row.origin)
                    .bind(row.insecure)
                    .bind(row.audience)
                    .bind(row.hostname)
                    .bind(row.pending)
                    .bind(row.removing)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            Ok(Exposed::Kept)
        }
        .await)
    }
}

#[async_trait]
impl SandboxRepo for Store {
    async fn list(&self, owner: UserId) -> Result<Vec<Sandbox>> {
        let rows: Vec<SandboxRow> = on_pool!(self.pool, |pool| {
            sqlx::query_as(select!("where s.owner = $1"))
                .bind(owner.0)
                .fetch_all(pool)
                .await
        })
        .map_err(db_error)?;
        sandboxes(rows)
    }

    async fn list_all(&self) -> Result<Vec<Sandbox>> {
        let rows: Vec<SandboxRow> = on_pool!(self.pool, |pool| {
            sqlx::query_as(select!("")).fetch_all(pool).await
        })
        .map_err(db_error)?;
        sandboxes(rows)
    }

    async fn by_name(&self, owner: UserId, name: &SandboxName) -> Result<Option<Sandbox>> {
        let rows: Vec<SandboxRow> = on_pool!(self.pool, |pool| {
            sqlx::query_as(select!("where s.owner = $1 and s.name = $2"))
                .bind(owner.0)
                .bind(name.as_str())
                .fetch_all(pool)
                .await
        })
        .map_err(db_error)?;
        Ok(sandboxes(rows)?.into_iter().next())
    }

    async fn insert(&self, sandbox: &Sandbox, max_per_owner: usize) -> Result<()> {
        let max = i64::try_from(max_per_owner).unwrap_or(i64::MAX);
        let admitted = on_pool!(self.pool, |pool| async {
            let mut tx = pool.begin().await?;
            // Writing the owner's row first serializes inserts for one owner, so the count below
            // sees every committed sandbox of theirs.
            sqlx::query("update users set default_sandbox = default_sandbox where id = $1")
                .bind(sandbox.owner.0)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "insert into sandboxes (id, owner, name, image, size, created_at, \
                 repository_url, repository_branch, reach_ports, reach_changed_at) \
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(&sandbox.id.0)
            .bind(sandbox.owner.0)
            .bind(sandbox.name.as_str())
            .bind(sandbox.image.to_string())
            .bind(sandbox.size.as_str())
            .bind(sandbox.created_at)
            .bind(sandbox.repository.as_ref().map(Repository::url))
            .bind(sandbox.repository.as_ref().and_then(Repository::branch))
            .bind(sandbox.reach.as_ref().map(reach_ports))
            .bind(sandbox.reach_changed_at)
            .execute(&mut *tx)
            .await?;
            let count: i64 = sqlx::query_scalar("select count(*) from sandboxes where owner = $1")
                .bind(sandbox.owner.0)
                .fetch_one(&mut *tx)
                .await?;
            if count > max {
                return Ok(false);
            }
            tx.commit().await?;
            Ok(true)
        }
        .await)
        .map_err(unique_as(format!(
            "sandbox {} already exists",
            sandbox.name
        )))?;
        if admitted {
            Ok(())
        } else {
            Err(Error::LimitReached(format!(
                "at most {max_per_owner} sandboxes per user"
            )))
        }
    }

    async fn delete(&self, owner: UserId, name: &SandboxName) -> Result<bool> {
        let deleted = on_pool!(self.pool, |pool| {
            sqlx::query("delete from sandboxes where owner = $1 and name = $2")
                .bind(owner.0)
                .bind(name.as_str())
                .execute(pool)
                .await
                .map(|done| done.rows_affected())
        })
        .map_err(db_error)?;
        Ok(deleted > 0)
    }

    async fn default_id(&self, owner: UserId) -> Result<Option<SandboxId>> {
        let picked: Option<Option<String>> = on_pool!(self.pool, |pool| {
            sqlx::query_scalar("select default_sandbox from users where id = $1")
                .bind(owner.0)
                .fetch_optional(pool)
                .await
        })
        .map_err(db_error)?;
        Ok(picked.flatten().map(SandboxId))
    }

    async fn set_default(&self, owner: UserId, id: &SandboxId) -> Result<()> {
        on_pool!(self.pool, |pool| {
            sqlx::query(
                "update users set default_sandbox = $2 where id = $1 \
                 and exists (select 1 from sandboxes where id = $2 and owner = $1)",
            )
            .bind(owner.0)
            .bind(&id.0)
            .execute(pool)
            .await
            .map(drop)
        })
        .map_err(db_error)
    }

    async fn record_start(
        &self,
        id: &SandboxId,
        at: DateTime<Utc>,
        token: &TokenHash,
        reach: Option<&ReachRequest>,
        connector: bool,
    ) -> Result<()> {
        on_pool!(self.pool, |pool| {
            sqlx::query(
                "update sandboxes set started_at = $2, token_hash = $3, reach_applied = $4, \
                 connector_applied = $5 where id = $1",
            )
            .bind(&id.0)
            .bind(at)
            .bind(token.as_str())
            .bind(reach.map(reach_ports))
            .bind(connector)
            .execute(pool)
            .await
            .map(drop)
        })
        .map_err(db_error)
    }

    async fn record_setup_change(&self, which: Changed<'_>, at: DateTime<Utc>) -> Result<()> {
        match which {
            Changed::Sandboxes(ids) => {
                for id in ids {
                    on_pool!(self.pool, |pool| {
                        sqlx::query("update sandboxes set setup_changed_at = $2 where id = $1")
                            .bind(&id.0)
                            .bind(at)
                            .execute(pool)
                            .await
                            .map(drop)
                    })
                    .map_err(db_error)?;
                }
                Ok(())
            }
            Changed::Every => on_pool!(self.pool, |pool| {
                sqlx::query("update sandboxes set setup_changed_at = $1")
                    .bind(at)
                    .execute(pool)
                    .await
                    .map(drop)
            })
            .map_err(db_error),
        }
    }

    async fn revoke_token(&self, id: &SandboxId) -> Result<()> {
        on_pool!(self.pool, |pool| {
            sqlx::query("update sandboxes set token_hash = null where id = $1")
                .bind(&id.0)
                .execute(pool)
                .await
                .map(drop)
        })
        .map_err(db_error)
    }

    async fn by_token(&self, token: &TokenHash) -> Result<Option<Sandbox>> {
        let rows: Vec<SandboxRow> = on_pool!(self.pool, |pool| {
            sqlx::query_as(select!("where s.token_hash = $1"))
                .bind(token.as_str())
                .fetch_all(pool)
                .await
        })
        .map_err(db_error)?;
        Ok(sandboxes(rows)?.into_iter().next())
    }

    async fn set_delete_at(&self, id: &SandboxId, at: Option<DateTime<Utc>>) -> Result<()> {
        on_pool!(self.pool, |pool| {
            sqlx::query("update sandboxes set delete_at = $2 where id = $1")
                .bind(&id.0)
                .bind(at)
                .execute(pool)
                .await
                .map(drop)
        })
        .map_err(db_error)
    }

    async fn due_for_deletion(&self, now: DateTime<Utc>) -> Result<Vec<Sandbox>> {
        let rows: Vec<SandboxRow> = on_pool!(self.pool, |pool| {
            sqlx::query_as(select!("where s.delete_at <= $1"))
                .bind(now)
                .fetch_all(pool)
                .await
        })
        .map_err(db_error)?;
        sandboxes(rows)
    }

    async fn set_reach(
        &self,
        id: &SandboxId,
        reach: Option<&ReachRequest>,
        at: DateTime<Utc>,
        max_per_member: Option<usize>,
    ) -> Result<()> {
        let max = reach
            .and(max_per_member)
            .map(|max| i64::try_from(max).unwrap_or(i64::MAX));
        let admitted = on_pool!(self.pool, |pool| async {
            let mut tx = pool.begin().await?;
            // Writing the owner's row first serializes reach changes for one owner, so the count
            // below sees every committed reach of theirs.
            sqlx::query(
                "update users set default_sandbox = default_sandbox \
                 where id = (select owner from sandboxes where id = $1)",
            )
            .bind(&id.0)
            .execute(&mut *tx)
            .await?;
            if let Some(max) = max {
                let had: Option<(Option<String>, Option<String>)> = sqlx::query_as(
                    "select reach_ports, reach_applied from sandboxes where id = $1",
                )
                .bind(&id.0)
                .fetch_optional(&mut *tx)
                .await?;
                if had == Some((None, None)) {
                    let count: i64 = sqlx::query_scalar(
                        "select count(*) from sandboxes \
                         where (reach_ports is not null or reach_applied is not null) \
                         and owner = (select owner from sandboxes where id = $1)",
                    )
                    .bind(&id.0)
                    .fetch_one(&mut *tx)
                    .await?;
                    if count >= max {
                        return Ok(false);
                    }
                }
            }
            sqlx::query(
                "update sandboxes set reach_ports = $2, reach_changed_at = $3 where id = $1",
            )
            .bind(&id.0)
            .bind(reach.map(reach_ports))
            .bind(at)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(true)
        }
        .await)
        .map_err(db_error)?;
        match max_per_member {
            Some(max) if !admitted => Err(past_reach_allowance(max)),
            _ => Ok(()),
        }
    }

    async fn set_exposures(
        &self,
        id: &SandboxId,
        exposures: &Exposures,
        max_per_member: Option<usize>,
    ) -> Result<()> {
        let max = max_per_member.map(|max| i64::try_from(max).unwrap_or(i64::MAX));
        let stored = StoredExposures::of(exposures)?;
        let exposed = self
            .write_exposures(id, &stored, max)
            .await
            .map_err(unique_as(
                "a hostname or private address it asks for is already taken".to_owned(),
            ))?;
        match (exposed, max_per_member) {
            (Exposed::PastAllowance, Some(max)) => Err(past_exposure_allowance(max)),
            (Exposed::Taken(message), _) => Err(Error::Conflict(message)),
            _ => Ok(()),
        }
    }

    async fn hostnames_taken(&self) -> Result<Vec<Hostname>> {
        let taken: Vec<String> = on_pool!(self.pool, |pool| {
            sqlx::query_scalar(
                "select hostname from exposures where hostname is not null order by hostname",
            )
            .fetch_all(pool)
            .await
        })
        .map_err(db_error)?;
        taken
            .iter()
            .map(|hostname| parsed("hostname", Hostname::parse(hostname)))
            .collect()
    }

    async fn private_addresses_taken(&self) -> Result<Vec<Ipv4Addr>> {
        let taken: Vec<String> = on_pool!(self.pool, |pool| {
            sqlx::query_scalar(
                "select private_address from sandboxes where private_address is not null",
            )
            .fetch_all(pool)
            .await
        })
        .map_err(db_error)?;
        let mut taken = taken
            .iter()
            .map(|address| parsed("private address", address.parse()))
            .collect::<Result<Vec<Ipv4Addr>>>()?;
        taken.sort();
        Ok(taken)
    }

    async fn client_state(&self, id: &SandboxId, client: &str) -> Result<Option<String>> {
        on_pool!(self.pool, |pool| {
            sqlx::query_scalar(
                "select state from sandbox_client_states where sandbox_id = $1 and client = $2",
            )
            .bind(&id.0)
            .bind(client)
            .fetch_optional(pool)
            .await
        })
        .map_err(db_error)
    }

    async fn set_client_state(&self, id: &SandboxId, client: &str, state: &str) -> Result<()> {
        on_pool!(self.pool, |pool| {
            sqlx::query(
                "insert into sandbox_client_states (sandbox_id, client, state) \
                 select id, $2, $3 from sandboxes where id = $1 \
                 on conflict (sandbox_id, client) do update set state = excluded.state",
            )
            .bind(&id.0)
            .bind(client)
            .bind(state)
            .execute(pool)
            .await
            .map(drop)
        })
        .map_err(db_error)
    }
}
