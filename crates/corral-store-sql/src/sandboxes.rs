use async_trait::async_trait;
use chrono::{DateTime, Utc};
use corral_core::domain::{
    Port, ReachRequest, Repository, Sandbox, SandboxId, SandboxImage, SandboxName, SizeKey,
    TokenHash, UserId,
};
use corral_core::ports::{Changed, SandboxRepo, past_reach_allowance};
use corral_core::{Error, Result};
use uuid::Uuid;

use crate::Store;
use corral_sql::{db_error, on_pool, parsed, unique_as};

/// A query for whole sandboxes, `$rest` after its `from`.
macro_rules! select {
    ($rest:literal) => {
        concat!(
            "select id, owner, name, image, size, created_at, started_at, setup_changed_at, \
             delete_at, repository_url, repository_branch, reach_ports, reach_changed_at, \
             reach_applied from sandboxes ",
            $rest
        )
    };
}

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
        })
    }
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

#[async_trait]
impl SandboxRepo for Store {
    async fn list(&self, owner: UserId) -> Result<Vec<Sandbox>> {
        let rows: Vec<SandboxRow> = on_pool!(self.pool, |pool| {
            sqlx::query_as(select!("where owner = $1 order by created_at, id"))
                .bind(owner.0)
                .fetch_all(pool)
                .await
        })
        .map_err(db_error)?;
        rows.into_iter().map(Sandbox::try_from).collect()
    }

    async fn list_all(&self) -> Result<Vec<Sandbox>> {
        let rows: Vec<SandboxRow> = on_pool!(self.pool, |pool| {
            sqlx::query_as(select!("order by created_at, id"))
                .fetch_all(pool)
                .await
        })
        .map_err(db_error)?;
        rows.into_iter().map(Sandbox::try_from).collect()
    }

    async fn by_name(&self, owner: UserId, name: &SandboxName) -> Result<Option<Sandbox>> {
        let row: Option<SandboxRow> = on_pool!(self.pool, |pool| {
            sqlx::query_as(select!("where owner = $1 and name = $2"))
                .bind(owner.0)
                .bind(name.as_str())
                .fetch_optional(pool)
                .await
        })
        .map_err(db_error)?;
        row.map(Sandbox::try_from).transpose()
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
    ) -> Result<()> {
        on_pool!(self.pool, |pool| {
            sqlx::query(
                "update sandboxes set started_at = $2, token_hash = $3, reach_applied = $4 \
                 where id = $1",
            )
            .bind(&id.0)
            .bind(at)
            .bind(token.as_str())
            .bind(reach.map(reach_ports))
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
        let row: Option<SandboxRow> = on_pool!(self.pool, |pool| {
            sqlx::query_as(select!("where token_hash = $1"))
                .bind(token.as_str())
                .fetch_optional(pool)
                .await
        })
        .map_err(db_error)?;
        row.map(Sandbox::try_from).transpose()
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
            sqlx::query_as(select!("where delete_at <= $1 order by created_at, id"))
                .bind(now)
                .fetch_all(pool)
                .await
        })
        .map_err(db_error)?;
        rows.into_iter().map(Sandbox::try_from).collect()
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
