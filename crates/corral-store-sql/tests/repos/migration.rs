use std::borrow::Cow;

use chrono::{DateTime, Utc};
use corral_core::domain::{
    Attachment, Audience, Entry, EntryId, Exposure, Hostname, Kept, Origin, Owner, Port, SandboxId,
    SandboxName, StoredValue, Target, UserId, VariableName,
};
use corral_core::ports::{SandboxRepo, SetupRepo};
use corral_sql::testing::Databases;
use corral_sql::{Migrations, Pool, on_pool};
use corral_store_sql::Store;
use sqlx::migrate::Migrator;
use uuid::Uuid;

type Moment = Option<DateTime<Utc>>;

/// The migrations before entries existed.
const BEFORE_ENTRIES: usize = 5;

/// The migrations before the entries' tables took the setup's names.
const BEFORE_SETUP: usize = 9;

/// The migrations before an audience was stored as JSON.
const BEFORE_AUDIENCES: usize = 12;

fn before(mut migrator: Migrator, count: usize) -> Migrator {
    migrator.migrations = Cow::Owned(migrator.migrations[..count].to_vec());
    migrator
}

async fn migrate_before(pool: &Pool, count: usize) {
    pool.migrate(Migrations::new(
        "store",
        before(sqlx::migrate!("migrations/sqlite"), count),
        before(sqlx::migrate!("migrations/postgres"), count),
    ))
    .await
    .unwrap();
}

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + seconds, 0).unwrap()
}

async fn exec(pool: &Pool, sql: &'static str, binds: (Uuid, &str, Option<DateTime<Utc>>)) {
    on_pool!(pool, |pool| {
        sqlx::query(sql)
            .bind(binds.0)
            .bind(binds.1)
            .bind(binds.2)
            .execute(pool)
            .await
            .map(drop)
    })
    .unwrap();
}

/// A database at the schema before entries, with users who changed credentials and users who
/// never did, keeps every row and hands each user over for adoption.
async fn upgrades_a_database_with_real_rows(databases: Databases) {
    let pool = databases.pool().await;
    migrate_before(&pool, BEFORE_ENTRIES).await;
    let (adam, eve) = (Uuid::new_v4(), Uuid::new_v4());
    for (id, handle, changed) in [(adam, "adam", Some(at(5))), (eve, "eve", None)] {
        exec(
            &pool,
            "insert into users (id, subject, handle, role, status, created_at, \
             credentials_changed_at) values ($1, 'local:' || $2, $2, 'member', 'active', \
             '2027-01-15T08:00:00Z', $3)",
            (id, handle, changed),
        )
        .await;
    }
    for (owner, name, created) in [(adam, "main", 0), (adam, "dev", 1), (eve, "main", 2)] {
        on_pool!(pool, |pool| {
            sqlx::query(
                "insert into sandboxes (id, owner, name, image, size, created_at, started_at) \
                 values ($1, $2, $3, 'base', 'small', $4, $5)",
            )
            .bind(format!("sbx-{}", Uuid::new_v4().simple()))
            .bind(owner)
            .bind(name)
            .bind(at(created - 10))
            .bind(at(1))
            .execute(pool)
            .await
            .map(drop)
        })
        .unwrap();
    }

    let store = Store::open(pool.clone()).await.unwrap();
    let changes: Vec<(String, Moment, Moment)> = {
        let mut changes = Vec::new();
        for owner in [adam, eve] {
            for sandbox in store.list(UserId(owner)).await.unwrap() {
                changes.push((
                    format!(
                        "{}.{}",
                        sandbox.name,
                        if owner == adam { "adam" } else { "eve" }
                    ),
                    sandbox.started_at,
                    sandbox.setup_changed_at,
                ));
            }
        }
        changes
    };
    assert_eq!(
        changes,
        [
            ("main.adam".to_owned(), Some(at(1)), Some(at(5))),
            ("dev.adam".to_owned(), Some(at(1)), Some(at(5))),
            ("main.eve".to_owned(), Some(at(1)), None),
        ]
    );
    assert!(
        store
            .by_name(UserId(adam), &SandboxName::parse("main").unwrap())
            .await
            .unwrap()
            .is_some()
    );
    let mut awaiting = store.awaiting_adoption().await.unwrap();
    awaiting.sort();
    let mut expected = vec![UserId(adam), UserId(eve)];
    expected.sort();
    assert_eq!(awaiting, expected);
    store.adopted(UserId(adam)).await.unwrap();
    assert_eq!(store.awaiting_adoption().await.unwrap(), [UserId(eve)]);

    let reopened = Store::open(pool).await.unwrap();
    assert_eq!(reopened.awaiting_adoption().await.unwrap(), [UserId(eve)]);
}

#[tokio::test]
async fn sqlite_upgrades_a_database_with_real_rows() {
    upgrades_a_database_with_real_rows(Databases::sqlite()).await;
}

#[tokio::test]
async fn postgres_upgrades_a_database_with_real_rows() {
    upgrades_a_database_with_real_rows(Databases::postgres().await).await;
}

/// A database with an entry attached to a sandbox with an override reads back the entry as the
/// member's, the attachment and when the sandbox's setup last changed once its tables take the
/// setup's names.
async fn keeps_entries_and_attachments_under_the_setups_names(databases: Databases) {
    let pool = databases.pool().await;
    migrate_before(&pool, BEFORE_SETUP).await;
    let (adam, entry) = (Uuid::new_v4(), Uuid::new_v4());
    let sandbox = format!("sbx-{}", Uuid::new_v4().simple());
    exec(
        &pool,
        "insert into users (id, subject, handle, role, status, created_at) \
         values ($1, 'local:' || $2, $2, 'member', 'active', $3)",
        (adam, "adam", Some(at(0))),
    )
    .await;
    on_pool!(pool, |pool| async {
        sqlx::query(
            "insert into sandboxes (id, owner, name, image, size, created_at, \
             environment_changed_at) values ($1, $2, 'main', 'base', 'small', $3, $4)",
        )
        .bind(&sandbox)
        .bind(adam)
        .bind(at(1))
        .bind(at(4))
        .execute(pool)
        .await?;
        sqlx::query(
            "insert into environment_entries (id, owner, kind, target, template, executable, \
             apply_to_new, content, size, set_at, created_at) \
             values ($1, $2, 'variable', 'EDITOR', false, false, true, $3, 3, $4, $4)",
        )
        .bind(entry)
        .bind(adam)
        .bind(b"vim".to_vec())
        .bind(at(2))
        .execute(pool)
        .await?;
        sqlx::query(
            "insert into environment_attachments (sandbox_id, entry_id, override_content, \
             override_size, override_set_at) values ($1, $2, $3, 4, $4)",
        )
        .bind(&sandbox)
        .bind(entry)
        .bind(b"nano".to_vec())
        .bind(at(3))
        .execute(pool)
        .await
        .map(drop)
    }
    .await)
    .unwrap();

    let store = Store::open(pool).await.unwrap();
    let owner = UserId(adam);
    assert_eq!(
        store.entries(owner).await.unwrap(),
        [Entry {
            id: EntryId(entry),
            owner: Owner::Member(owner),
            target: Target::Variable(VariableName::parse("EDITOR").unwrap()),
            template: false,
            executable: false,
            apply_to_new: true,
            value: StoredValue {
                kept: Kept::Plain(b"vim".to_vec()),
                set_at: at(2),
            },
            created_at: at(2),
        }]
    );
    assert_eq!(
        store.attachments(owner).await.unwrap(),
        [Attachment {
            sandbox: SandboxId(sandbox),
            entry: EntryId(entry),
            overriding: Some(StoredValue {
                kept: Kept::Plain(b"nano".to_vec()),
                set_at: at(3),
            }),
        }]
    );
    assert_eq!(store.shared_entries().await.unwrap(), []);
    let main = store
        .by_name(owner, &SandboxName::parse("main").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(main.setup_changed_at, Some(at(4)));
}

#[tokio::test]
async fn sqlite_keeps_entries_and_attachments_under_the_setups_names() {
    keeps_entries_and_attachments_under_the_setups_names(Databases::sqlite()).await;
}

#[tokio::test]
async fn postgres_keeps_entries_and_attachments_under_the_setups_names() {
    keeps_entries_and_attachments_under_the_setups_names(Databases::postgres().await).await;
}

/// A database with hostnames exposed to "Only me" and to "Anyone" before an audience was stored
/// as JSON reads both back with their audiences, and the private port beside them without one.
async fn keeps_the_audiences_of_exposed_hostnames(databases: Databases) {
    let pool = databases.pool().await;
    migrate_before(&pool, BEFORE_AUDIENCES).await;
    let adam = Uuid::new_v4();
    let sandbox = format!("sbx-{}", Uuid::new_v4().simple());
    exec(
        &pool,
        "insert into users (id, subject, handle, role, status, created_at) \
         values ($1, 'local:' || $2, $2, 'member', 'active', $3)",
        (adam, "adam", Some(at(0))),
    )
    .await;
    on_pool!(pool, |pool| async {
        sqlx::query(
            "insert into sandboxes (id, owner, name, image, size, created_at) \
             values ($1, $2, 'main', 'base', 'small', $3)",
        )
        .bind(&sandbox)
        .bind(adam)
        .bind(at(1))
        .execute(pool)
        .await?;
        for (port, kind, origin, audience, hostname) in [
            (
                8080,
                "hostname",
                Some("http"),
                Some("only-me"),
                Some("adam.corral.example"),
            ),
            (
                8443,
                "hostname",
                Some("https"),
                Some("anyone"),
                Some("docs.corral.example"),
            ),
            (5432, "private", None, None, None),
        ] {
            sqlx::query(
                "insert into exposures (sandbox_id, port, protocol, kind, origin, insecure, \
                 audience, hostname, pending, removing) \
                 values ($1, $2, 'tcp', $3, $4, false, $5, $6, false, false)",
            )
            .bind(&sandbox)
            .bind(port)
            .bind(kind)
            .bind(origin)
            .bind(audience)
            .bind(hostname)
            .execute(pool)
            .await?;
        }
        Ok::<_, sqlx::Error>(())
    }
    .await)
    .unwrap();

    let store = Store::open(pool).await.unwrap();
    let main = store
        .by_name(UserId(adam), &SandboxName::parse("main").unwrap())
        .await
        .unwrap()
        .unwrap();
    let hostname = |port: &str, origin, audience, name: &str| Exposure::Hostname {
        port: Port::parse(port).unwrap(),
        origin,
        audience,
        hostname: Hostname::parse(name).unwrap(),
        pending: false,
        audience_pending: false,
        removing: false,
    };
    assert_eq!(
        main.exposures.ports,
        [
            Exposure::Private {
                port: Port::parse("5432/tcp").unwrap(),
                pending: false,
                removing: false,
            },
            hostname(
                "8080/tcp",
                Origin::Http,
                Audience::OnlyMe,
                "adam.corral.example"
            ),
            hostname(
                "8443/tcp",
                Origin::Https { insecure: false },
                Audience::Anyone,
                "docs.corral.example"
            ),
        ]
    );
}

#[tokio::test]
async fn sqlite_keeps_the_audiences_of_exposed_hostnames() {
    keeps_the_audiences_of_exposed_hostnames(Databases::sqlite()).await;
}

#[tokio::test]
async fn postgres_keeps_the_audiences_of_exposed_hostnames() {
    keeps_the_audiences_of_exposed_hostnames(Databases::postgres().await).await;
}
