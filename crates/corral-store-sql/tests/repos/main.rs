mod migration;

use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use corral_core::Error;
use corral_core::app::Allowance;
use corral_core::contract::{repos, settings, setup};
use corral_core::domain::{
    Exposures, Handle, ImageKey, Role, Sandbox, SandboxId, SandboxImage, SandboxName, SizeKey,
    User, UserId, UserStatus,
};
use corral_core::ports::{SandboxRepo, SettingsRepo, UserRepo};
use corral_sql::testing::Databases;
use corral_sql::{Pool, on_pool};
use corral_store_sql::Store;
use uuid::Uuid;

async fn meets_every_repo_contract(url: &str) {
    Store::open(Pool::connect(url).await.expect("connect"))
        .await
        .expect("open");
    let store = Arc::new(
        Store::open(Pool::connect(url).await.expect("reconnect"))
            .await
            .expect("reopen a migrated database"),
    );
    repos::every_repo(&*store, &*store, &*store).await;
    setup::setup_repo(&*store, &*store, &*store).await;
    settings::settings_repo(&*store, &*store).await;

    let gone = repos::deleting_a_user_leaves_nothing_of_them(&*store, &*store, &*store).await;
    let pool = Pool::connect(url).await.expect("raw connection");
    for table in [
        "users where id",
        "ssh_keys where user_id",
        "sandboxes where owner",
    ] {
        let sql = format!("select count(*) from {table} = $1");
        let left: i64 = on_pool!(pool, |pool| {
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(gone.id.0)
                .fetch_one(pool)
                .await
        })
        .unwrap();
        assert_eq!(left, 0, "{table}");
    }
}

#[tokio::test]
async fn sqlite_meets_every_repo_contract() {
    let sqlite = Databases::sqlite();
    meets_every_repo_contract(&sqlite.url().await).await;
}

#[tokio::test]
async fn postgres_meets_every_repo_contract() {
    let postgres = Databases::postgres().await;
    meets_every_repo_contract(&postgres.url().await).await;
}

async fn a_scheduled_deletion_outlives_the_store(url: &str) {
    let owner = user();
    let sandbox = Sandbox {
        id: SandboxId("sbx-scheduled".to_owned()),
        owner: owner.id,
        name: SandboxName::parse("main").unwrap(),
        image: SandboxImage::Catalog(ImageKey::parse("default").unwrap()),
        size: SizeKey::parse("small").unwrap(),
        created_at: Utc::now(),
        started_at: None,
        setup_changed_at: None,
        delete_at: None,
        repository: None,
        reach: None,
        reach_changed_at: None,
        reach_applied: None,
        connector_applied: false,
        exposures: Exposures::default(),
    };
    let at = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    {
        let store = Store::open(Pool::connect(url).await.unwrap())
            .await
            .unwrap();
        UserRepo::insert(&store, &owner).await.unwrap();
        SandboxRepo::insert(&store, &sandbox, 5).await.unwrap();
        store.set_delete_at(&sandbox.id, Some(at)).await.unwrap();
    }
    let reopened = Store::open(Pool::connect(url).await.unwrap())
        .await
        .unwrap();
    let due: Vec<(SandboxId, Option<DateTime<Utc>>)> = reopened
        .due_for_deletion(at)
        .await
        .unwrap()
        .into_iter()
        .map(|sandbox| (sandbox.id, sandbox.delete_at))
        .collect();
    assert_eq!(due, [(sandbox.id, Some(at))]);
}

#[tokio::test]
async fn sqlite_keeps_a_scheduled_deletion_across_a_restart() {
    let sqlite = Databases::sqlite();
    a_scheduled_deletion_outlives_the_store(&sqlite.url().await).await;
}

#[tokio::test]
async fn postgres_keeps_a_scheduled_deletion_across_a_restart() {
    let postgres = Databases::postgres().await;
    a_scheduled_deletion_outlives_the_store(&postgres.url().await).await;
}

#[tokio::test]
async fn a_corrupt_settings_row_is_an_internal_error() {
    let sqlite = Databases::sqlite();
    let pool = sqlite.pool().await;
    let store = Store::open(pool.clone()).await.expect("open");
    on_pool!(pool, |pool| {
        sqlx::query(
            "insert into settings (key, value, updated_at) values ('catalog', '{\"images\":', $1)",
        )
        .bind(Utc::now())
        .execute(pool)
        .await
        .map(drop)
    })
    .unwrap();
    assert!(matches!(
        SettingsRepo::catalog(&store).await,
        Err(Error::Internal { context, .. }) if context == "stored catalog"
    ));
}

#[tokio::test]
async fn deleting_a_user_removes_their_allowance() {
    let sqlite = Databases::sqlite();
    let store = Store::open(sqlite.pool().await).await.expect("open");
    let owner = user();
    UserRepo::insert(&store, &owner).await.unwrap();
    let allowance = Allowance { max_sandboxes: 7 };
    store
        .set_allowance(owner.id, Some(&allowance))
        .await
        .unwrap();
    assert!(UserRepo::delete(&store, owner.id).await.unwrap());
    assert_eq!(store.allowance(owner.id).await.unwrap(), None);
    store
        .set_allowance(owner.id, Some(&allowance))
        .await
        .unwrap();
    assert_eq!(store.allowance(owner.id).await.unwrap(), None);
}

fn user() -> User {
    User {
        id: UserId(Uuid::new_v4()),
        subject: "subject-adam".to_owned(),
        handle: Handle::parse("adam").unwrap(),
        email: None,
        picture: None,
        role: Role::Member,
        status: UserStatus::Active,
        created_at: Utc::now(),
        hostname_templates: None,
    }
}

#[tokio::test]
async fn sqlite_sub_second_timestamps_round_trip_in_order() {
    let sqlite = Databases::sqlite();
    let store = Store::open(sqlite.pool().await).await.expect("open");
    let owner = user();
    UserRepo::insert(&store, &owner).await.unwrap();
    let second = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let chronological: Vec<Sandbox> = [
        TimeDelta::zero(),
        TimeDelta::nanoseconds(1),
        TimeDelta::microseconds(1),
        TimeDelta::milliseconds(500),
        TimeDelta::seconds(1),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, offset)| Sandbox {
        id: SandboxId(format!("sbx-{}", 9 - i)),
        owner: owner.id,
        name: SandboxName::parse(&format!("box-{}", 9 - i)).unwrap(),
        image: SandboxImage::Catalog(ImageKey::parse("default").unwrap()),
        size: SizeKey::parse("small").unwrap(),
        created_at: second + offset,
        started_at: None,
        setup_changed_at: None,
        delete_at: None,
        repository: None,
        reach: None,
        reach_changed_at: None,
        reach_applied: None,
        connector_applied: false,
        exposures: Exposures::default(),
    })
    .collect();

    for sandbox in chronological.iter().rev() {
        SandboxRepo::insert(&store, sandbox, 5).await.unwrap();
    }
    assert_eq!(
        SandboxRepo::list(&store, owner.id).await.unwrap(),
        chronological
    );
}

/// An entry row is a member's, with an owner and no shared kind, or everyone's, with a shared kind
/// and no owner.
async fn a_row_with_both_or_neither_of_an_owner_and_a_shared_kind_is_refused(databases: Databases) {
    let pool = databases.pool().await;
    let store = Store::open(pool.clone()).await.expect("open");
    let member = user();
    UserRepo::insert(&store, &member).await.unwrap();
    let insert = async |owner: Option<Uuid>, shared: Option<&str>| {
        on_pool!(pool, |pool| {
            sqlx::query(
                "insert into setup_entries (id, owner, shared, kind, target, template, \
                 executable, apply_to_new, content, size, set_at, created_at) \
                 values ($1, $2, $3, 'variable', 'X', false, false, true, $4, 1, $5, $5)",
            )
            .bind(Uuid::new_v4())
            .bind(owner)
            .bind(shared)
            .bind(b"x".to_vec())
            .bind(Utc::now())
            .execute(pool)
            .await
            .map(drop)
        })
    };
    for (owner, shared) in [
        (None, None),
        (Some(member.id.0), Some("offered")),
        (None, Some("always")),
    ] {
        assert!(insert(owner, shared).await.is_err(), "{owner:?} {shared:?}");
    }
    for (owner, shared) in [
        (Some(member.id.0), None),
        (None, Some("required")),
        (None, Some("offered")),
    ] {
        insert(owner, shared).await.expect("a well-formed row");
    }
}

#[tokio::test]
async fn sqlite_refuses_a_row_with_both_or_neither_of_an_owner_and_a_shared_kind() {
    a_row_with_both_or_neither_of_an_owner_and_a_shared_kind_is_refused(Databases::sqlite()).await;
}

#[tokio::test]
async fn postgres_refuses_a_row_with_both_or_neither_of_an_owner_and_a_shared_kind() {
    a_row_with_both_or_neither_of_an_owner_and_a_shared_kind_is_refused(
        Databases::postgres().await,
    )
    .await;
}
