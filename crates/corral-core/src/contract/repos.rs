use std::net::Ipv4Addr;

use chrono::{DateTime, Utc};
use futures_util::future::join_all;
use ssh_key::PublicKey;
use ssh_key::public::{Ed25519PublicKey, KeyData};
use uuid::Uuid;

use super::{at, new_user, seed_user, unique};
use crate::domain::{
    Audience, Email, Exposure, Exposures, GroupName, Handle, Hostname, HostnameTemplates, ImageKey,
    ImageReference, Origin, Port, ReachRequest, Repository, Role, Sandbox, SandboxDefaults,
    SandboxId, SandboxImage, SandboxName, SecretId, Share, SizeKey, SshKey, SshPublicKey,
    TokenHash, Tunnel, TunnelPhase, TunnelRef, User, UserId, UserStatus,
};
use crate::ports::{Changed, KeyRepo, SandboxRepo, UserRepo};
use crate::{Error, Result};

pub async fn every_repo(users: &dyn UserRepo, keys: &dyn KeyRepo, sandboxes: &dyn SandboxRepo) {
    user_repo(users).await;
    sandbox_defaults(users).await;
    key_repo(users, keys).await;
    sandbox_repo(users, sandboxes).await;
    a_repository_round_trips(users, sandboxes).await;
    a_reach_round_trips(users, sandboxes).await;
    sandbox_tokens(users, sandboxes).await;
    scheduled_deletions(users, sandboxes).await;
    client_states(users, sandboxes).await;
    setup_change_times(users, sandboxes).await;
    sandbox_limit_holds_under_concurrent_inserts(users, sandboxes).await;
    reach_allowance_holds_under_concurrent_requests(users, sandboxes).await;
    a_removed_reach_counts_until_the_next_start(users, sandboxes).await;
    a_start_records_whether_it_ran_a_connector(users, sandboxes).await;
    hostname_templates_per_user_round_trip(users).await;
    exposures_round_trip_and_the_taken_sets_list_them(users, sandboxes).await;
    exposures_are_replaced_whole_and_a_delete_frees_them(users, sandboxes).await;
    a_hostname_or_address_another_sandbox_holds_is_a_conflict(users, sandboxes).await;
    an_allowance_of_one_port_says_so(users, sandboxes).await;
    exposure_allowance_holds_under_concurrent_requests(users, sandboxes).await;
    deleting_a_user_leaves_nothing_of_them(users, keys, sandboxes).await;
}

async fn user_repo(repo: &dyn UserRepo) {
    let older = new_user("adam", at(1));
    let newer = User {
        email: None,
        picture: None,
        ..new_user("eve", at(2))
    };
    repo.insert(&newer).await.expect("insert newer user");
    repo.insert(&older).await.expect("insert older user");

    assert_eq!(repo.get(older.id).await.unwrap(), Some(older.clone()));
    assert_eq!(repo.get(newer.id).await.unwrap(), Some(newer.clone()));
    assert_eq!(
        repo.by_subject(&older.subject).await.unwrap(),
        Some(older.clone())
    );
    assert_eq!(
        repo.by_handle(&older.handle).await.unwrap(),
        Some(older.clone())
    );
    assert_eq!(repo.get(UserId(Uuid::new_v4())).await.unwrap(), None);
    assert_eq!(repo.by_subject(&unique("nobody")).await.unwrap(), None);
    assert_eq!(
        repo.by_handle(&handle(&unique("nobody"))).await.unwrap(),
        None
    );
    let ours = |users: Vec<User>| -> Vec<User> {
        users
            .into_iter()
            .filter(|u| u.id == older.id || u.id == newer.id)
            .collect()
    };
    assert_eq!(
        ours(repo.list().await.unwrap()),
        vec![older.clone(), newer.clone()]
    );

    let duplicates = [
        User {
            subject: unique("subject"),
            handle: handle(&unique("other")),
            ..older.clone()
        },
        User {
            id: UserId(Uuid::new_v4()),
            handle: handle(&unique("other")),
            ..older.clone()
        },
        User {
            id: UserId(Uuid::new_v4()),
            subject: unique("subject"),
            ..older.clone()
        },
    ];
    for duplicate in duplicates {
        assert!(
            matches!(
                repo.insert(&duplicate).await,
                Err(Error::Conflict(message))
                    if message == format!("user {} already exists", duplicate.handle)
            ),
            "{duplicate:?}"
        );
        assert_ne!(repo.get(duplicate.id).await.unwrap(), Some(duplicate));
    }

    let updated = User {
        handle: handle(&unique("renamed")),
        email: None,
        picture: None,
        role: Role::Admin,
        status: UserStatus::Deleting,
        ..older.clone()
    };
    repo.update(&updated).await.expect("update user");
    assert_eq!(repo.get(older.id).await.unwrap(), Some(updated.clone()));
    assert_eq!(repo.by_handle(&older.handle).await.unwrap(), None);
    assert_eq!(
        repo.by_handle(&updated.handle).await.unwrap(),
        Some(updated.clone())
    );

    let taking_a_handle = User {
        handle: newer.handle.clone(),
        ..updated.clone()
    };
    assert!(matches!(
        repo.update(&taking_a_handle).await,
        Err(Error::Conflict(message)) if message == format!("user {} already exists", newer.handle)
    ));
    assert_eq!(repo.get(older.id).await.unwrap(), Some(updated));

    let absent = new_user("ghost", at(3));
    assert!(matches!(
        repo.update(&absent).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(repo.get(absent.id).await.unwrap(), None);
}

async fn sandbox_defaults(repo: &dyn UserRepo) {
    let adam = seed_user(repo, "adam").await;
    let eve = seed_user(repo, "eve").await;
    assert_eq!(repo.sandbox_defaults(adam.id).await.unwrap(), None);
    let picked = defaults("tools", "large");
    repo.set_sandbox_defaults(adam.id, &defaults("base", "small"))
        .await
        .expect("set defaults");
    repo.set_sandbox_defaults(adam.id, &picked)
        .await
        .expect("change defaults");
    let ghost = UserId(Uuid::new_v4());
    repo.set_sandbox_defaults(ghost, &picked)
        .await
        .expect("set defaults for nobody");
    repo.update(&User {
        email: None,
        ..adam.clone()
    })
    .await
    .expect("update the user");
    assert_eq!(repo.sandbox_defaults(adam.id).await.unwrap(), Some(picked));
    assert_eq!(repo.sandbox_defaults(eve.id).await.unwrap(), None);
    assert_eq!(repo.sandbox_defaults(ghost).await.unwrap(), None);
}

async fn key_repo(users: &dyn UserRepo, keys: &dyn KeyRepo) {
    let adam = seed_user(users, "adam").await;
    let eve = seed_user(users, "eve").await;
    let older = new_key(adam.id, 1);
    let newer = new_key(adam.id, 2);
    let eves = new_key(eve.id, 3);
    for key in [&newer, &older, &eves] {
        keys.insert(key).await.expect("insert key");
    }

    assert_eq!(
        keys.list(adam.id).await.unwrap(),
        vec![older.clone(), newer.clone()]
    );
    assert_eq!(keys.list(eve.id).await.unwrap(), vec![eves.clone()]);
    assert_eq!(keys.list(UserId(Uuid::new_v4())).await.unwrap(), vec![]);
    assert_eq!(
        keys.by_public_key(&older.public_key).await.unwrap(),
        Some(older.clone())
    );
    assert_eq!(
        keys.by_public_key(&new_key(adam.id, 0).public_key)
            .await
            .unwrap(),
        None
    );

    let duplicates = [
        SshKey {
            id: Uuid::new_v4(),
            user_id: eve.id,
            ..older.clone()
        },
        SshKey {
            public_key: new_key(adam.id, 0).public_key,
            ..older.clone()
        },
    ];
    for duplicate in duplicates {
        assert!(
            matches!(
                keys.insert(&duplicate).await,
                Err(Error::Conflict(message)) if message == format!(
                    "key {} already registered",
                    duplicate.public_key.fingerprint()
                )
            ),
            "{duplicate:?}"
        );
    }
    assert_eq!(
        keys.list(adam.id).await.unwrap(),
        vec![older.clone(), newer.clone()]
    );
    assert_eq!(keys.list(eve.id).await.unwrap(), vec![eves.clone()]);

    assert!(!keys.delete(eve.id, older.id).await.unwrap());
    assert_eq!(
        keys.list(adam.id).await.unwrap(),
        vec![older.clone(), newer.clone()]
    );
    assert!(keys.delete(adam.id, older.id).await.unwrap());
    assert!(!keys.delete(adam.id, older.id).await.unwrap());
    assert_eq!(keys.list(adam.id).await.unwrap(), vec![newer]);
    assert_eq!(keys.by_public_key(&older.public_key).await.unwrap(), None);
}

async fn sandbox_repo(users: &dyn UserRepo, sandboxes: &dyn SandboxRepo) {
    let adam = seed_user(users, "adam").await;
    let eve = seed_user(users, "eve").await;
    let main = new_sandbox(adam.id, "main", 1);
    let eves_main = new_sandbox(eve.id, "main", 2);
    let dev = named_image_sandbox(adam.id, "dev", 3);
    for sandbox in [&dev, &eves_main, &main] {
        sandboxes.insert(sandbox, 2).await.expect("insert sandbox");
    }

    assert_eq!(
        sandboxes.list(adam.id).await.unwrap(),
        vec![main.clone(), dev.clone()]
    );
    let ours: Vec<Sandbox> = sandboxes
        .list_all()
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.owner == adam.id || s.owner == eve.id)
        .collect();
    assert_eq!(ours, vec![main.clone(), eves_main.clone(), dev.clone()]);
    assert_eq!(
        sandboxes.by_name(adam.id, &main.name).await.unwrap(),
        Some(main.clone())
    );
    assert_eq!(
        sandboxes.by_name(eve.id, &main.name).await.unwrap(),
        Some(eves_main.clone())
    );
    assert_eq!(
        sandboxes
            .by_name(adam.id, &sandbox_name("missing"))
            .await
            .unwrap(),
        None
    );

    let duplicates = [
        new_sandbox(adam.id, "main", 4),
        Sandbox {
            name: sandbox_name("other"),
            ..main.clone()
        },
    ];
    for duplicate in duplicates {
        assert!(
            matches!(
                sandboxes.insert(&duplicate, 5).await,
                Err(Error::Conflict(message))
                    if message == format!("sandbox {} already exists", duplicate.name)
            ),
            "{duplicate:?}"
        );
    }
    assert!(matches!(
        sandboxes.insert(&new_sandbox(adam.id, "third", 4), 2).await,
        Err(Error::LimitReached(_))
    ));
    assert_eq!(
        sandboxes.list(adam.id).await.unwrap(),
        vec![main.clone(), dev.clone()]
    );

    assert_eq!(sandboxes.default_id(adam.id).await.unwrap(), None);
    sandboxes.set_default(adam.id, &dev.id).await.unwrap();
    sandboxes.set_default(adam.id, &eves_main.id).await.unwrap();
    sandboxes.set_default(eve.id, &dev.id).await.unwrap();
    assert_eq!(
        sandboxes.default_id(adam.id).await.unwrap(),
        Some(dev.id.clone())
    );
    assert_eq!(sandboxes.default_id(eve.id).await.unwrap(), None);

    let (token, nothing) = (TokenHash::of(&unique("token")), SandboxId(unique("sbx")));
    for (id, second) in [(&main.id, 7), (&main.id, 8), (&nothing, 8)] {
        let started = sandboxes.record_start(id, at(second), &token, None, false);
        started.await.expect("record a start, of nothing too");
    }
    let main = Sandbox {
        started_at: Some(at(8)),
        ..main
    };
    assert_eq!(
        sandboxes.by_name(adam.id, &main.name).await.unwrap(),
        Some(main.clone())
    );
    assert_eq!(
        sandboxes.list(adam.id).await.unwrap(),
        vec![main.clone(), dev.clone()]
    );
    assert!(sandboxes.list_all().await.unwrap().contains(&main));
    assert_eq!(
        sandboxes.by_name(eve.id, &eves_main.name).await.unwrap(),
        Some(eves_main.clone())
    );

    assert!(!sandboxes.delete(eve.id, &dev.name).await.unwrap());
    assert!(sandboxes.delete(adam.id, &dev.name).await.unwrap());
    assert!(!sandboxes.delete(adam.id, &dev.name).await.unwrap());
    assert_eq!(sandboxes.default_id(adam.id).await.unwrap(), None);
    assert_eq!(sandboxes.list(adam.id).await.unwrap(), vec![main]);
    assert_eq!(sandboxes.list(eve.id).await.unwrap(), vec![eves_main]);
}

async fn a_repository_round_trips(users: &dyn UserRepo, sandboxes: &dyn SandboxRepo) {
    let adam = seed_user(users, "adam").await;
    let repository = |url: &str, branch: Option<&str>| Some(Repository::new(url, branch).unwrap());
    let branched = Sandbox {
        repository: repository("https://github.com/adamaq01/corral.git", Some("feat/setup")),
        ..new_sandbox(adam.id, "branched", 1)
    };
    let unbranched = Sandbox {
        repository: repository("git@github.com:me/y", None),
        ..new_sandbox(adam.id, "unbranched", 2)
    };
    let plain = new_sandbox(adam.id, "plain", 3);
    for sandbox in [&branched, &unbranched, &plain] {
        sandboxes.insert(sandbox, 3).await.expect("insert sandbox");
    }
    assert_eq!(
        sandboxes.list(adam.id).await.unwrap(),
        vec![branched.clone(), unbranched.clone(), plain.clone()]
    );
    for sandbox in [branched, unbranched, plain] {
        assert_eq!(
            sandboxes.by_name(adam.id, &sandbox.name).await.unwrap(),
            Some(sandbox)
        );
    }
}

async fn a_reach_round_trips(users: &dyn UserRepo, sandboxes: &dyn SandboxRepo) {
    let adam = seed_user(users, "adam").await;
    let web = reach(&["8080/tcp", "53/udp", "8080/udp"]);
    let made_with_reach = Sandbox {
        reach: Some(web.clone()),
        reach_changed_at: Some(at(1)),
        ..new_sandbox(adam.id, "web", 1)
    };
    let main = new_sandbox(adam.id, "main", 2);
    for sandbox in [&made_with_reach, &main] {
        sandboxes.insert(sandbox, 5).await.expect("insert sandbox");
    }
    assert_eq!(
        sandboxes
            .by_name(adam.id, &made_with_reach.name)
            .await
            .unwrap(),
        Some(made_with_reach.clone())
    );

    let game = reach(&["25565/tcp"]);
    sandboxes
        .set_reach(&main.id, Some(&game), at(5), None)
        .await
        .unwrap();
    sandboxes
        .set_reach(&SandboxId(unique("sbx")), Some(&web), at(7), Some(1))
        .await
        .expect("reach nothing");
    let main = Sandbox {
        reach: Some(game),
        reach_changed_at: Some(at(5)),
        ..main
    };
    assert_eq!(
        sandboxes.list(adam.id).await.unwrap(),
        vec![made_with_reach.clone(), main]
    );

    sandboxes
        .set_reach(&made_with_reach.id, None, at(8), Some(1))
        .await
        .unwrap();
    assert_eq!(
        sandboxes
            .by_name(adam.id, &made_with_reach.name)
            .await
            .unwrap(),
        Some(Sandbox {
            reach: None,
            reach_changed_at: Some(at(8)),
            ..made_with_reach
        })
    );
}

async fn setup_change_times(users: &dyn UserRepo, sandboxes: &dyn SandboxRepo) {
    let adam = seed_user(users, "adam").await;
    let (main, dev, other) = (
        new_sandbox(adam.id, "main", 1),
        new_sandbox(adam.id, "dev", 2),
        new_sandbox(adam.id, "other", 3),
    );
    for sandbox in [&main, &dev, &other] {
        sandboxes.insert(sandbox, 5).await.expect("insert sandbox");
    }
    let nothing = SandboxId(unique("sbx"));
    sandboxes
        .record_setup_change(
            Changed::Sandboxes(&[main.id.clone(), dev.id.clone(), nothing]),
            at(5),
        )
        .await
        .expect("record a change, of nothing too");
    sandboxes
        .record_setup_change(Changed::Sandboxes(std::slice::from_ref(&dev.id)), at(6))
        .await
        .expect("record a later change");
    sandboxes
        .record_setup_change(Changed::Sandboxes(&[]), at(7))
        .await
        .expect("record a change of no sandbox");
    let changed: Vec<(String, Option<DateTime<Utc>>)> = sandboxes
        .list(adam.id)
        .await
        .unwrap()
        .into_iter()
        .map(|sandbox| (sandbox.name.to_string(), sandbox.setup_changed_at))
        .collect();
    assert_eq!(
        changed,
        [
            ("main".to_owned(), Some(at(5))),
            ("dev".to_owned(), Some(at(6))),
            ("other".to_owned(), None)
        ]
    );
    sandboxes
        .record_setup_change(Changed::Every, at(8))
        .await
        .expect("record a change of every sandbox");
    let every = sandboxes.list_all().await.unwrap();
    assert!(every.iter().any(|sandbox| sandbox.id == other.id));
    assert!(
        every
            .iter()
            .all(|sandbox| sandbox.setup_changed_at == Some(at(8))),
        "{every:?}"
    );
}

async fn sandbox_tokens(users: &dyn UserRepo, sandboxes: &dyn SandboxRepo) {
    let adam = seed_user(users, "adam").await;
    let eve = seed_user(users, "eve").await;
    let main = new_sandbox(adam.id, "main", 1);
    let dev = new_sandbox(adam.id, "dev", 2);
    let eves = new_sandbox(eve.id, "main", 3);
    for sandbox in [&main, &dev, &eves] {
        sandboxes.insert(sandbox, 5).await.expect("insert sandbox");
    }
    let token = |label: &str| TokenHash::of(&unique(label));
    let (first, second, theirs) = (token("first"), token("second"), token("theirs"));
    sandboxes
        .record_start(&main.id, at(7), &first, None, false)
        .await
        .unwrap();
    sandboxes
        .record_start(&eves.id, at(7), &theirs, None, false)
        .await
        .unwrap();
    sandboxes
        .record_start(&main.id, at(8), &second, None, false)
        .await
        .unwrap();
    let holder = async |token: &TokenHash| {
        sandboxes
            .by_token(token)
            .await
            .unwrap()
            .map(|sandbox| (sandbox.id, sandbox.started_at))
    };

    assert_eq!(holder(&second).await, Some((main.id.clone(), Some(at(8)))));
    assert_eq!(holder(&theirs).await, Some((eves.id.clone(), Some(at(7)))));
    assert_eq!(holder(&first).await, None, "a start replaces the token");
    assert_eq!(holder(&token("never")).await, None);

    sandboxes.revoke_token(&main.id).await.unwrap();
    sandboxes.revoke_token(&main.id).await.unwrap();
    assert_eq!(holder(&second).await, None);
    assert_eq!(holder(&theirs).await, Some((eves.id.clone(), Some(at(7)))));

    sandboxes
        .record_start(&dev.id, at(9), &first, None, false)
        .await
        .unwrap();
    assert_eq!(holder(&first).await, Some((dev.id.clone(), Some(at(9)))));
    assert!(sandboxes.delete(adam.id, &dev.name).await.unwrap());
    assert_eq!(
        holder(&first).await,
        None,
        "a deleted sandbox's token goes too"
    );
}

async fn client_states(users: &dyn UserRepo, sandboxes: &dyn SandboxRepo) {
    let adam = seed_user(users, "adam").await;
    let main = new_sandbox(adam.id, "main", 1);
    sandboxes.insert(&main, 5).await.expect("insert sandbox");
    assert_eq!(
        sandboxes.client_state(&main.id, "herdr").await.unwrap(),
        None
    );

    sandboxes
        .set_client_state(&main.id, "herdr", r#"{"id":"a"}"#)
        .await
        .unwrap();
    sandboxes
        .set_client_state(&main.id, "herdr", r#"{"id":"b"}"#)
        .await
        .unwrap();
    sandboxes
        .set_client_state(&main.id, "other", "kept apart")
        .await
        .unwrap();
    assert_eq!(
        sandboxes.client_state(&main.id, "herdr").await.unwrap(),
        Some(r#"{"id":"b"}"#.to_owned())
    );
    assert_eq!(
        sandboxes.client_state(&main.id, "other").await.unwrap(),
        Some("kept apart".to_owned())
    );
    let nobody = SandboxId(unique("sbx"));
    sandboxes
        .set_client_state(&nobody, "herdr", "{}")
        .await
        .expect("keep nothing");
    assert_eq!(
        sandboxes.client_state(&nobody, "herdr").await.unwrap(),
        None
    );

    sandboxes.delete(adam.id, &main.name).await.unwrap();
    sandboxes.insert(&main, 5).await.expect("insert it again");
    assert_eq!(
        sandboxes.client_state(&main.id, "herdr").await.unwrap(),
        None,
        "a delete forgets what was kept"
    );
}

async fn scheduled_deletions(users: &dyn UserRepo, sandboxes: &dyn SandboxRepo) {
    let adam = seed_user(users, "adam").await;
    assert!(!users.deletes_from_inside(adam.id).await.unwrap());
    users.set_deletes_from_inside(adam.id, true).await.unwrap();
    assert!(users.deletes_from_inside(adam.id).await.unwrap());
    users
        .set_deletes_from_inside(UserId(Uuid::new_v4()), true)
        .await
        .expect("allow it for nobody");
    users.set_deletes_from_inside(adam.id, false).await.unwrap();
    assert!(!users.deletes_from_inside(adam.id).await.unwrap());

    let (old, new, kept) = (
        new_sandbox(adam.id, "old", 1),
        new_sandbox(adam.id, "new", 2),
        new_sandbox(adam.id, "kept", 3),
    );
    for sandbox in [&new, &kept, &old] {
        sandboxes.insert(sandbox, 5).await.expect("insert sandbox");
    }
    sandboxes
        .set_delete_at(&new.id, Some(at(20)))
        .await
        .unwrap();
    sandboxes
        .set_delete_at(&old.id, Some(at(10)))
        .await
        .unwrap();
    sandboxes
        .set_delete_at(&kept.id, Some(at(10)))
        .await
        .unwrap();
    sandboxes.set_delete_at(&kept.id, None).await.unwrap();
    sandboxes
        .set_delete_at(&SandboxId(unique("sbx")), Some(at(0)))
        .await
        .expect("schedule nothing");
    let due = async |seconds: i64| -> Vec<(String, Option<DateTime<Utc>>)> {
        let swept = sandboxes.due_for_deletion(at(seconds)).await.unwrap();
        swept
            .into_iter()
            .filter(|sandbox| sandbox.owner == adam.id)
            .map(|sandbox| (sandbox.name.to_string(), sandbox.delete_at))
            .collect()
    };

    assert_eq!(due(9).await, []);
    assert_eq!(due(10).await, [("old".to_owned(), Some(at(10)))]);
    assert_eq!(
        due(30).await,
        [
            ("old".to_owned(), Some(at(10))),
            ("new".to_owned(), Some(at(20)))
        ]
    );
    assert_eq!(
        sandboxes
            .by_name(adam.id, &new.name)
            .await
            .unwrap()
            .unwrap()
            .delete_at,
        Some(at(20))
    );
    assert_eq!(
        sandboxes
            .by_name(adam.id, &kept.name)
            .await
            .unwrap()
            .unwrap()
            .delete_at,
        None
    );
}

async fn sandbox_limit_holds_under_concurrent_inserts(
    users: &dyn UserRepo,
    sandboxes: &dyn SandboxRepo,
) {
    const MAX: usize = 3;
    let adam = seed_user(users, "adam").await;
    let candidates: Vec<Sandbox> = (0..4 * MAX)
        .map(|n| new_sandbox(adam.id, &format!("box-{n}"), 1))
        .collect();
    let outcomes = join_all(
        candidates
            .iter()
            .map(|sandbox| sandboxes.insert(sandbox, MAX)),
    )
    .await;
    let (mut admitted, mut refused) = (0, 0);
    for outcome in outcomes {
        match outcome {
            Ok(()) => admitted += 1,
            Err(Error::LimitReached(_)) => refused += 1,
            Err(other) => panic!("{other:?}"),
        }
    }
    assert_eq!((admitted, refused), (MAX, 3 * MAX));
    assert_eq!(sandboxes.list(adam.id).await.unwrap().len(), MAX);
}

async fn reach_allowance_holds_under_concurrent_requests(
    users: &dyn UserRepo,
    sandboxes: &dyn SandboxRepo,
) {
    const MAX: usize = 2;
    let adam = seed_user(users, "adam").await;
    let eve = seed_user(users, "eve").await;
    let web = reach(&["8080/tcp"]);
    let eves = new_sandbox(eve.id, "main", 1);
    sandboxes.insert(&eves, 1).await.expect("insert sandbox");
    sandboxes
        .set_reach(&eves.id, Some(&web), at(1), Some(1))
        .await
        .expect("eve's reach");
    let candidates: Vec<Sandbox> = (0..4 * MAX)
        .map(|n| new_sandbox(adam.id, &format!("box-{n}"), 1))
        .collect();
    for sandbox in &candidates {
        sandboxes
            .insert(sandbox, 4 * MAX)
            .await
            .expect("insert sandbox");
    }
    let outcomes = join_all(
        candidates
            .iter()
            .map(|sandbox| sandboxes.set_reach(&sandbox.id, Some(&web), at(2), Some(MAX))),
    )
    .await;
    let (mut admitted, mut refused) = (Vec::new(), Vec::new());
    for (sandbox, outcome) in candidates.iter().zip(outcomes) {
        match outcome {
            Ok(()) => admitted.push(sandbox),
            Err(Error::LimitReached(message)) => {
                assert_eq!(
                    message,
                    "you already have 2 sandboxes with reach, the most this Corral allows"
                );
                refused.push(sandbox);
            }
            Err(other) => panic!("{other:?}"),
        }
    }
    assert_eq!((admitted.len(), refused.len()), (MAX, 3 * MAX));
    let with_reach = async || {
        let theirs = sandboxes.list(adam.id).await.unwrap();
        let mut names: Vec<String> = theirs
            .into_iter()
            .filter(|sandbox| sandbox.reach.is_some())
            .map(|sandbox| sandbox.name.to_string())
            .collect();
        names.sort();
        names
    };
    let names = |picked: &[&Sandbox]| {
        let mut names: Vec<String> = picked.iter().map(|s| s.name.to_string()).collect();
        names.sort();
        names
    };
    assert_eq!(with_reach().await, names(&admitted));

    let game = reach(&["25565/tcp"]);
    sandboxes
        .set_reach(&admitted[0].id, Some(&game), at(3), Some(MAX))
        .await
        .expect("one with reach changes its ports at the allowance");
    sandboxes
        .set_reach(&admitted[1].id, Some(&game), at(3), Some(1))
        .await
        .expect("one with reach keeps it past a lowered allowance");
    assert!(matches!(
        sandboxes
            .set_reach(&refused[0].id, Some(&web), at(4), Some(MAX))
            .await,
        Err(Error::LimitReached(_))
    ));
    sandboxes
        .set_reach(&admitted[0].id, None, at(5), Some(MAX))
        .await
        .expect("clear a reach");
    sandboxes
        .set_reach(&refused[0].id, Some(&web), at(6), Some(MAX))
        .await
        .expect("the place it left");
    sandboxes
        .set_reach(&refused[1].id, Some(&web), at(7), None)
        .await
        .expect("no allowance counts nothing");
    assert_eq!(
        with_reach().await,
        names(&[admitted[1], refused[0], refused[1]])
    );
}

async fn a_removed_reach_counts_until_the_next_start(
    users: &dyn UserRepo,
    sandboxes: &dyn SandboxRepo,
) {
    let adam = seed_user(users, "adam").await;
    let (a, b) = (new_sandbox(adam.id, "a", 1), new_sandbox(adam.id, "b", 2));
    for sandbox in [&a, &b] {
        sandboxes.insert(sandbox, 5).await.expect("insert sandbox");
    }
    let web = reach(&["8080/tcp"]);
    let token = TokenHash::of(&unique("token"));
    sandboxes
        .set_reach(&a.id, Some(&web), at(1), Some(1))
        .await
        .unwrap();
    sandboxes
        .record_start(&a.id, at(2), &token, Some(&web), false)
        .await
        .unwrap();
    let applied = async || {
        let a = sandboxes.by_name(adam.id, &a.name).await.unwrap();
        a.and_then(|a| a.reach_applied)
    };
    assert_eq!(applied().await, Some(web.clone()));

    sandboxes
        .set_reach(&a.id, None, at(3), Some(1))
        .await
        .unwrap();
    assert!(matches!(
        sandboxes.set_reach(&b.id, Some(&web), at(4), Some(1)).await,
        Err(Error::LimitReached(message))
            if message == "you already have 1 sandbox with reach, the most this Corral allows"
    ));
    sandboxes
        .set_reach(&a.id, Some(&web), at(5), Some(1))
        .await
        .expect("the one holding the reach asks for it back");
    sandboxes
        .set_reach(&a.id, None, at(6), Some(1))
        .await
        .unwrap();

    sandboxes
        .record_start(&a.id, at(7), &token, None, false)
        .await
        .unwrap();
    assert_eq!(applied().await, None);
    sandboxes
        .set_reach(&b.id, Some(&web), at(8), Some(1))
        .await
        .expect("the place a start without reach left");
}

async fn a_start_records_whether_it_ran_a_connector(
    users: &dyn UserRepo,
    sandboxes: &dyn SandboxRepo,
) {
    let adam = seed_user(users, "adam").await;
    let main = new_sandbox(adam.id, "main", 1);
    sandboxes.insert(&main, 5).await.expect("insert sandbox");
    let applied = async || {
        let main = sandboxes.by_name(adam.id, &main.name).await.unwrap();
        main.map(|main| main.connector_applied)
    };
    assert_eq!(applied().await, Some(false), "never started, it ran none");

    let token = TokenHash::of(&unique("token"));
    for (second, connector) in [(2, true), (3, true), (4, false), (5, true)] {
        sandboxes
            .record_start(&main.id, at(second), &token, None, connector)
            .await
            .unwrap();
        assert_eq!(applied().await, Some(connector), "the start at {second}");
    }
    let listed = sandboxes.list(adam.id).await.unwrap();
    let listed: Vec<bool> = listed.iter().map(|main| main.connector_applied).collect();
    assert_eq!(listed, [true]);
}

async fn hostname_templates_per_user_round_trip(users: &dyn UserRepo) {
    let adam = seed_user(users, "adam").await;
    let eve = seed_user(users, "eve").await;
    assert_eq!(adam.hostname_templates, None);
    let own = HostnameTemplates::new(vec![
        "{{ sandbox }}-{{ user }}.{{ domain }}".to_owned(),
        "{{ hash(8, user, sandbox) }}.{{ domain }}".to_owned(),
    ])
    .expect("valid templates");
    users
        .set_hostname_templates(adam.id, Some(&HostnameTemplates::default()))
        .await
        .expect("set templates");
    users
        .set_hostname_templates(adam.id, Some(&own))
        .await
        .expect("replace templates");
    users
        .set_hostname_templates(UserId(Uuid::new_v4()), Some(&own))
        .await
        .expect("set templates for nobody");
    let with_own = User {
        hostname_templates: Some(own.clone()),
        ..adam.clone()
    };
    assert_eq!(users.get(adam.id).await.unwrap(), Some(with_own.clone()));
    assert_eq!(
        users.by_handle(&adam.handle).await.unwrap(),
        Some(with_own.clone())
    );
    assert!(users.list().await.unwrap().contains(&with_own));
    assert_eq!(users.get(eve.id).await.unwrap(), Some(eve));

    users
        .update(&User {
            email: None,
            ..adam.clone()
        })
        .await
        .expect("update the user");
    assert_eq!(
        users
            .get(adam.id)
            .await
            .unwrap()
            .unwrap()
            .hostname_templates,
        Some(own),
        "an update leaves the templates"
    );
    users
        .set_hostname_templates(adam.id, None)
        .await
        .expect("clear templates");
    assert_eq!(
        users
            .get(adam.id)
            .await
            .unwrap()
            .unwrap()
            .hostname_templates,
        None
    );
}

/// One exposure of each kind, at `first` and `second` and two more, through a live tunnel.
fn every_kind_exposed(first: &Hostname, second: &Hostname, address: Ipv4Addr) -> Exposures {
    let mut exposed = Exposures {
        tunnel: Some(Tunnel {
            r#ref: TunnelRef {
                id: unique("tunnel"),
            },
            token: SecretId::generate(),
            phase: TunnelPhase::Live,
        }),
        private_address: Some(address),
        ingress_version: 3,
        ingress_pending: true,
        ports: Vec::new(),
    };
    for exposure in [
        Exposure::Hostname {
            port: port("8080/tcp"),
            origin: Origin::Http,
            audience: Audience::OnlyMe,
            hostname: first.clone(),
            pending: false,
            audience_pending: true,
            removing: false,
        },
        Exposure::Hostname {
            port: port("8443/tcp"),
            origin: Origin::Https { insecure: true },
            audience: Audience::Anyone,
            hostname: second.clone(),
            pending: true,
            audience_pending: false,
            removing: false,
        },
        Exposure::Hostname {
            port: port("9443/tcp"),
            origin: Origin::Https { insecure: false },
            audience: Audience::People(
                Share::new(
                    vec![Email::parse("bob@example.com").expect("an email address")],
                    vec![GroupName::parse("family").expect("a group")],
                    vec![Handle::parse("eve").expect("a handle")],
                )
                .expect("a share"),
            ),
            hostname: hostname("api"),
            pending: false,
            audience_pending: false,
            removing: true,
        },
        Exposure::Private {
            port: port("53/udp"),
            pending: true,
            removing: false,
        },
        Exposure::Private {
            port: port("5432/tcp"),
            pending: false,
            removing: false,
        },
    ] {
        exposed.expose(exposure).expect("a valid exposure");
    }
    exposed
}

async fn exposures_of(sandboxes: &dyn SandboxRepo, sandbox: &Sandbox) -> Option<Exposures> {
    let read = sandboxes.by_name(sandbox.owner, &sandbox.name).await;
    read.unwrap().map(|sandbox| sandbox.exposures)
}

async fn exposures_round_trip_and_the_taken_sets_list_them(
    users: &dyn UserRepo,
    sandboxes: &dyn SandboxRepo,
) {
    let adam = seed_user(users, "adam").await;
    let (web, db) = (
        new_sandbox(adam.id, "web", 1),
        new_sandbox(adam.id, "db", 2),
    );
    for sandbox in [&web, &db] {
        sandboxes.insert(sandbox, 5).await.expect("insert sandbox");
    }
    let address = Ipv4Addr::new(100, 64, 0, 7);
    let exposed = every_kind_exposed(&hostname("web"), &hostname("docs"), address);
    sandboxes
        .set_exposures(&web.id, &exposed, Some(5))
        .await
        .expect("set exposures");
    sandboxes
        .set_exposures(&SandboxId(unique("sbx")), &exposed, Some(5))
        .await
        .expect("expose nothing");
    let web = Sandbox {
        exposures: exposed.clone(),
        ..web
    };
    assert_eq!(
        sandboxes.by_name(adam.id, &web.name).await.unwrap(),
        Some(web.clone())
    );
    assert_eq!(
        sandboxes.list(adam.id).await.unwrap(),
        vec![web.clone(), db.clone()]
    );
    assert!(sandboxes.list_all().await.unwrap().contains(&web));
    let presented = TokenHash::of(&unique("token"));
    sandboxes
        .record_start(&web.id, at(4), &presented, None, false)
        .await
        .unwrap();
    assert_eq!(
        sandboxes
            .by_token(&presented)
            .await
            .unwrap()
            .map(|s| s.exposures),
        Some(exposed.clone())
    );
    let taken = sandboxes.hostnames_taken().await.unwrap();
    for hostname in exposed.ports.iter().filter_map(exposed_hostname) {
        assert!(taken.contains(hostname), "{hostname} in {taken:?}");
    }
    assert_eq!(
        exposures_of(sandboxes, &db).await,
        Some(Exposures::default())
    );
}

async fn exposures_are_replaced_whole_and_a_delete_frees_them(
    users: &dyn UserRepo,
    sandboxes: &dyn SandboxRepo,
) {
    let adam = seed_user(users, "adam").await;
    let web = new_sandbox(adam.id, "web", 1);
    sandboxes.insert(&web, 5).await.expect("insert sandbox");
    let (first, second) = (hostname("web"), hostname("docs"));
    let address = Ipv4Addr::new(100, 64, 0, 8);
    let exposed = every_kind_exposed(&first, &second, address);
    sandboxes
        .set_exposures(&web.id, &exposed, None)
        .await
        .expect("set exposures");
    let fewer = Exposures {
        tunnel: exposed.tunnel.clone().map(|tunnel| Tunnel {
            phase: TunnelPhase::Deleting,
            ..tunnel
        }),
        private_address: None,
        ingress_version: 4,
        ingress_pending: false,
        ports: exposed
            .ports
            .iter()
            .filter(|exposure| exposed_hostname(exposure) == Some(&second))
            .cloned()
            .collect(),
    };
    sandboxes
        .set_exposures(&web.id, &fewer, None)
        .await
        .expect("replace exposures");
    assert_eq!(exposures_of(sandboxes, &web).await, Some(fewer));
    let taken = sandboxes.hostnames_taken().await.unwrap();
    assert!(
        taken.contains(&second) && !taken.contains(&first),
        "{taken:?}"
    );

    let made_exposed = Sandbox {
        exposures: exposed,
        ..new_sandbox(adam.id, "made", 3)
    };
    sandboxes
        .insert(&made_exposed, 5)
        .await
        .expect("insert sandbox");
    assert_eq!(
        exposures_of(sandboxes, &made_exposed).await,
        Some(Exposures::default()),
        "a sandbox starts without exposures"
    );

    assert!(sandboxes.delete(adam.id, &web.name).await.unwrap());
    assert!(!sandboxes.hostnames_taken().await.unwrap().contains(&second));
}

async fn a_hostname_or_address_another_sandbox_holds_is_a_conflict(
    users: &dyn UserRepo,
    sandboxes: &dyn SandboxRepo,
) {
    let adam = seed_user(users, "adam").await;
    let eve = seed_user(users, "eve").await;
    let (adams, eves) = (
        new_sandbox(adam.id, "main", 1),
        new_sandbox(eve.id, "main", 2),
    );
    for sandbox in [&adams, &eves] {
        sandboxes.insert(sandbox, 5).await.expect("insert sandbox");
    }
    let name = hostname("main");
    let address = Ipv4Addr::new(100, 64, 1, 1);
    let exposing = |hostname: &Hostname, address: Option<Ipv4Addr>| {
        let mut exposures = Exposures {
            private_address: address,
            ..Exposures::default()
        };
        exposures
            .expose(Exposure::Hostname {
                port: port("8080/tcp"),
                origin: Origin::Http,
                audience: Audience::OnlyMe,
                hostname: hostname.clone(),
                pending: true,
                audience_pending: false,
                removing: false,
            })
            .expect("a valid exposure");
        exposures
    };
    sandboxes
        .set_exposures(&adams.id, &exposing(&name, Some(address)), None)
        .await
        .expect("adam's exposures");
    for (exposures, message) in [
        (
            exposing(&name, None),
            format!("hostname {name} is already taken"),
        ),
        (
            exposing(&hostname("eve"), Some(address)),
            format!("private address {address} is already taken"),
        ),
    ] {
        assert!(
            matches!(
                sandboxes.set_exposures(&eves.id, &exposures, None).await,
                Err(Error::Conflict(refused)) if refused == message
            ),
            "{message}"
        );
    }
    assert_eq!(
        sandboxes
            .by_name(eve.id, &eves.name)
            .await
            .unwrap()
            .map(|s| s.exposures),
        Some(Exposures::default())
    );
    sandboxes
        .set_exposures(&adams.id, &exposing(&name, Some(address)), None)
        .await
        .expect("a sandbox keeps its own hostname and address");

    let contested = hostname("contested");
    let mut candidates = Vec::new();
    for n in 0..4 {
        let owner = seed_user(users, &format!("rival-{n}")).await;
        let sandbox = new_sandbox(owner.id, "main", 3);
        sandboxes.insert(&sandbox, 5).await.expect("insert sandbox");
        candidates.push(sandbox);
    }
    let wanted = exposing(&contested, None);
    let outcomes = join_all(
        candidates
            .iter()
            .map(|sandbox| sandboxes.set_exposures(&sandbox.id, &wanted, None)),
    )
    .await;
    let (mut admitted, mut refused) = (0, 0);
    for outcome in outcomes {
        match outcome {
            Ok(()) => admitted += 1,
            Err(Error::Conflict(_)) => refused += 1,
            Err(other) => panic!("{other:?}"),
        }
    }
    assert_eq!((admitted, refused), (1, 3));
}

fn one_exposed(text: &str) -> Exposures {
    let mut exposures = Exposures::default();
    exposures
        .expose(Exposure::Private {
            port: port(text),
            pending: true,
            removing: false,
        })
        .expect("a valid exposure");
    exposures
}

async fn an_allowance_of_one_port_says_so(users: &dyn UserRepo, sandboxes: &dyn SandboxRepo) {
    let eve = seed_user(users, "eve").await;
    let (main, dev) = (
        new_sandbox(eve.id, "main", 1),
        new_sandbox(eve.id, "dev", 2),
    );
    for sandbox in [&main, &dev] {
        sandboxes.insert(sandbox, 5).await.expect("insert sandbox");
    }
    sandboxes
        .set_exposures(&main.id, &one_exposed("8080/tcp"), Some(1))
        .await
        .expect("eve's exposure");
    let past_allowance = |result: Result<()>| {
        matches!(result, Err(Error::LimitReached(message))
            if message == "you already expose 1 port, the most this Corral allows")
    };
    assert!(past_allowance(
        sandboxes
            .set_exposures(&dev.id, &one_exposed("8080/tcp"), Some(1))
            .await
    ));
    let mut removing = one_exposed("8080/tcp");
    removing.ports[0].mark_removing();
    sandboxes
        .set_exposures(&main.id, &removing, Some(1))
        .await
        .expect("eve's exposure being removed");
    assert!(
        past_allowance(
            sandboxes
                .set_exposures(&dev.id, &one_exposed("8080/tcp"), Some(1))
                .await
        ),
        "a port being removed counts until it is gone"
    );
}

async fn exposure_allowance_holds_under_concurrent_requests(
    users: &dyn UserRepo,
    sandboxes: &dyn SandboxRepo,
) {
    const MAX: usize = 3;
    let adam = seed_user(users, "adam").await;
    let candidates: Vec<Sandbox> = (0..4 * MAX)
        .map(|n| new_sandbox(adam.id, &format!("box-{n}"), 1))
        .collect();
    for sandbox in &candidates {
        sandboxes
            .insert(sandbox, 4 * MAX)
            .await
            .expect("insert sandbox");
    }
    let web = one_exposed("8080/tcp");
    let outcomes = join_all(
        candidates
            .iter()
            .map(|sandbox| sandboxes.set_exposures(&sandbox.id, &web, Some(MAX))),
    )
    .await;
    let (mut admitted, mut refused) = (Vec::new(), Vec::new());
    for (sandbox, outcome) in candidates.iter().zip(outcomes) {
        match outcome {
            Ok(()) => admitted.push(sandbox),
            Err(Error::LimitReached(message)) => {
                assert_eq!(
                    message,
                    "you already expose 3 ports, the most this Corral allows"
                );
                refused.push(sandbox);
            }
            Err(other) => panic!("{other:?}"),
        }
    }
    assert_eq!((admitted.len(), refused.len()), (MAX, 3 * MAX));
    let exposed = async || {
        let theirs = sandboxes.list(adam.id).await.unwrap();
        let mut names: Vec<String> = theirs
            .into_iter()
            .filter(|sandbox| !sandbox.exposures.ports.is_empty())
            .map(|sandbox| sandbox.name.to_string())
            .collect();
        names.sort();
        names
    };
    let names = |picked: &[&Sandbox]| {
        let mut names: Vec<String> = picked.iter().map(|s| s.name.to_string()).collect();
        names.sort();
        names
    };
    assert_eq!(exposed().await, names(&admitted));

    let mut two = one_exposed("8080/tcp");
    two.expose(Exposure::Private {
        port: port("53/udp"),
        pending: true,
        removing: false,
    })
    .expect("a valid exposure");
    assert!(matches!(
        sandboxes
            .set_exposures(&admitted[0].id, &two, Some(MAX))
            .await,
        Err(Error::LimitReached(_))
    ));
    for (sandbox, exposures, max, expected) in [
        (
            admitted[0],
            one_exposed("3000/tcp"),
            MAX,
            "changes its port at the allowance",
        ),
        (
            admitted[1],
            one_exposed("3000/tcp"),
            1,
            "keeps its ports past a lowered one",
        ),
        (admitted[2], Exposures::default(), MAX, "unexposes"),
        (refused[0], web.clone(), MAX, "takes the place it left"),
    ] {
        sandboxes
            .set_exposures(&sandbox.id, &exposures, Some(max))
            .await
            .expect(expected);
    }
    sandboxes
        .set_exposures(&refused[1].id, &two, None)
        .await
        .expect("no allowance counts nothing");
    assert_eq!(
        exposed().await,
        names(&[admitted[0], admitted[1], refused[0], refused[1]])
    );
}

fn hostname(label: &str) -> Hostname {
    Hostname::parse(&format!("{}.corral.example", unique(label))).expect("valid hostname")
}

fn exposed_hostname(exposure: &Exposure) -> Option<&Hostname> {
    match exposure {
        Exposure::Hostname { hostname, .. } => Some(hostname),
        Exposure::Private { .. } => None,
    }
}

fn port(text: &str) -> Port {
    Port::parse(text).expect("valid port")
}

/// Deletes the way `Accounts` does, sandboxes and keys before the user, and returns the user.
pub async fn deleting_a_user_leaves_nothing_of_them(
    users: &dyn UserRepo,
    keys: &dyn KeyRepo,
    sandboxes: &dyn SandboxRepo,
) -> User {
    let gone = seed_user(users, "gone").await;
    let kept = seed_user(users, "kept").await;
    let key = new_key(gone.id, 1);
    keys.insert(&key).await.expect("insert key");
    keys.insert(&new_key(kept.id, 1)).await.expect("insert key");
    let theirs = [
        new_sandbox(gone.id, "main", 1),
        new_sandbox(gone.id, "dev", 2),
    ];
    for sandbox in &theirs {
        sandboxes.insert(sandbox, 5).await.expect("insert sandbox");
    }
    sandboxes
        .insert(&new_sandbox(kept.id, "main", 1), 5)
        .await
        .expect("insert sandbox");
    sandboxes
        .set_default(gone.id, &theirs[1].id)
        .await
        .expect("set default");
    users
        .set_sandbox_defaults(gone.id, &defaults("tools", "large"))
        .await
        .expect("set sandbox defaults");

    for sandbox in &theirs {
        assert!(sandboxes.delete(gone.id, &sandbox.name).await.unwrap());
    }
    assert!(keys.delete(gone.id, key.id).await.unwrap());
    assert!(users.delete(gone.id).await.unwrap());
    assert!(!users.delete(gone.id).await.unwrap());

    assert_eq!(users.get(gone.id).await.unwrap(), None);
    assert_eq!(users.by_subject(&gone.subject).await.unwrap(), None);
    assert_eq!(users.by_handle(&gone.handle).await.unwrap(), None);
    assert!(!users.list().await.unwrap().contains(&gone));
    assert_eq!(keys.list(gone.id).await.unwrap(), []);
    assert_eq!(keys.by_public_key(&key.public_key).await.unwrap(), None);
    assert_eq!(sandboxes.list(gone.id).await.unwrap(), []);
    assert_eq!(sandboxes.default_id(gone.id).await.unwrap(), None);
    assert_eq!(users.get(kept.id).await.unwrap(), Some(kept.clone()));
    assert_eq!(keys.list(kept.id).await.unwrap().len(), 1);
    assert_eq!(sandboxes.list(kept.id).await.unwrap().len(), 1);

    let again = User {
        id: UserId(Uuid::new_v4()),
        ..gone.clone()
    };
    users
        .insert(&again)
        .await
        .expect("reuse the subject and handle");
    keys.insert(&SshKey {
        id: Uuid::new_v4(),
        user_id: again.id,
        ..key
    })
    .await
    .expect("reuse the key");
    assert_eq!(sandboxes.list(again.id).await.unwrap(), []);
    assert_eq!(users.sandbox_defaults(again.id).await.unwrap(), None);
    gone
}

fn handle(value: &str) -> Handle {
    Handle::parse(value).expect("valid handle")
}

fn sandbox_name(value: &str) -> SandboxName {
    SandboxName::parse(value).expect("valid sandbox name")
}

fn defaults(image: &str, size: &str) -> SandboxDefaults {
    SandboxDefaults {
        image: ImageKey::parse(image).unwrap(),
        size: SizeKey::parse(size).unwrap(),
    }
}

fn new_key(user_id: UserId, created: i64) -> SshKey {
    let id = Uuid::new_v4();
    SshKey {
        id,
        user_id,
        label: unique("laptop"),
        public_key: public_key(id),
        created_at: at(created),
    }
}

fn public_key(seed: Uuid) -> SshPublicKey {
    let mut bytes = [0; 32];
    bytes[..16].copy_from_slice(seed.as_bytes());
    let key = PublicKey::new(KeyData::Ed25519(Ed25519PublicKey(bytes)), "");
    SshPublicKey::parse(&key.to_openssh().expect("encodable key")).expect("valid key")
}

/// A sandbox of an image its owner named, which reads back as it was written.
fn named_image_sandbox(owner: UserId, name: &str, created: i64) -> Sandbox {
    Sandbox {
        image: SandboxImage::Named(ImageReference::parse("ghcr.io/acme/tools:1").unwrap()),
        ..new_sandbox(owner, name, created)
    }
}

pub(super) fn new_sandbox(owner: UserId, name: &str, created: i64) -> Sandbox {
    Sandbox {
        id: SandboxId(unique("sbx")),
        owner,
        name: sandbox_name(name),
        image: SandboxImage::Catalog(ImageKey::parse("default").unwrap()),
        size: SizeKey::parse("small").unwrap(),
        created_at: at(created),
        started_at: None,
        setup_changed_at: None,
        delete_at: None,
        repository: None,
        reach: None,
        reach_changed_at: None,
        reach_applied: None,
        connector_applied: false,
        exposures: Exposures::default(),
    }
}

fn reach(ports: &[&str]) -> ReachRequest {
    ReachRequest::new(ports.iter().map(|text| port(text)).collect()).expect("valid reach")
}
