use std::collections::HashMap;

use chrono::{DateTime, SubsecRound, TimeDelta, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::{
    CompletedReader, DeletionStore, PostgresVerificationStore, RedactionMarker, RedactionStore,
    Status,
};
use crate::{db, testing};

async fn seed_check(
    pool: &PgPool,
    account_id: Uuid,
    created_at: DateTime<Utc>,
    passed_at: Option<DateTime<Utc>>,
) -> Uuid {
    let id = Uuid::new_v4();
    let mut tx = db::user_tx(pool, account_id).await.unwrap();
    sqlx::query("INSERT INTO app.identity_verifications (id, account_id, persona_inquiry_id, status, created_at, updated_at) VALUES ($1, $2, $3, 'created', $4, $4)")
        .bind(id)
        .bind(account_id)
        .bind(format!("native_{id}"))
        .bind(created_at)
        .execute(&mut *tx)
        .await
        .unwrap();
    if let Some(passed_at) = passed_at {
        sqlx::query("UPDATE app.identity_verifications SET status = 'completed', last_event_at = $2 WHERE id = $1")
            .bind(id)
            .bind(passed_at)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    id
}

async fn place_hold(migrator: &PgPool, verification_id: Uuid) -> Uuid {
    let hold_id = Uuid::new_v4();
    sqlx::query("INSERT INTO app.identity_verification_holds (id, verification_id, case_reference, approved_by) VALUES ($1, $2, 'case-1', 'counsel')")
        .bind(hold_id)
        .bind(verification_id)
        .execute(migrator)
        .await
        .unwrap();
    hold_id
}

async fn release_hold(migrator: &PgPool, hold_id: Uuid) {
    sqlx::query("UPDATE app.identity_verification_holds SET released_at = now(), released_by = 'counsel' WHERE id = $1")
        .bind(hold_id)
        .execute(migrator)
        .await
        .unwrap();
}

async fn due_set(store: &PostgresVerificationStore, retention: i32, cap: i32) -> Vec<Uuid> {
    store
        .list_due_for_redaction(retention, cap, 500)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.id)
        .collect()
}

#[tokio::test]
async fn verification_store_lifecycle() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let store = PostgresVerificationStore::new(pool.clone());
    let account_id = testing::signed_up_account(&pool).await;
    let other = testing::signed_up_account(&pool).await;
    let reference = format!("native_{}", Uuid::new_v4());
    let at = Utc::now().trunc_subsecs(0);

    store.record_pass(account_id, &reference, at).await.unwrap();
    assert!(store.record_pass(account_id, &reference, at).await.is_err());
    assert!(store.has_completed(account_id).await.unwrap());
    let latest = store.latest_completed(account_id).await.unwrap().unwrap();
    assert_eq!(latest.completed_at, at);
    assert!(!store.has_completed(other).await.unwrap());
    assert!(store.latest_completed(other).await.unwrap().is_none());
}

#[tokio::test]
async fn redaction_queries_honor_retention_holds_and_cap() {
    let (Some(app), Some(migrator)) = (testing::pool().await, testing::migration_pool().await)
    else {
        return;
    };
    let store = PostgresVerificationStore::new(app.clone());
    let now = Utc::now().trunc_subsecs(0);
    let days = |count: i64| now - TimeDelta::days(count);
    let fixtures = [
        ("old completed", days(40), Some(days(31)), "", true),
        ("recent completed", days(12), Some(days(10)), "", false),
        ("old but held", days(40), Some(days(31)), "active", false),
        (
            "held past the cap",
            days(1200),
            Some(days(1100)),
            "active",
            true,
        ),
        (
            "old with released hold",
            days(40),
            Some(days(31)),
            "released",
            true,
        ),
        ("never finished", days(45), None, "", true),
        ("just created", now, None, "", false),
    ];
    let mut ids = Vec::new();
    for (_, created_at, event_at, hold, _) in fixtures {
        let account_id = testing::signed_up_account(&app).await;
        let id = seed_check(&app, account_id, created_at, event_at).await;
        if !hold.is_empty() {
            let hold_id = place_hold(&migrator, id).await;
            if hold == "released" {
                release_hold(&migrator, hold_id).await;
            }
        }
        ids.push(id);
    }

    let due = due_set(&store, 30, 1095).await;
    for ((name, _, _, _, want), id) in fixtures.iter().zip(&ids) {
        assert_eq!(due.contains(id), *want, "{name}");
    }
    assert!(!due_set(&store, -5, -5).await.contains(&ids[6]));

    store.mark_redacted(ids[0]).await.unwrap();
    store.mark_redacted(ids[0]).await.unwrap();
    assert!(!due_set(&store, 30, 1095).await.contains(&ids[0]));
    let (redacted, status): (bool, String) = sqlx::query_as(
        "SELECT redacted_at IS NOT NULL, status FROM app.identity_verifications WHERE id = $1",
    )
    .bind(ids[0])
    .fetch_one(&migrator)
    .await
    .unwrap();
    assert!(redacted);
    assert_eq!(status, Status::Completed.as_str());

    let placed = sqlx::query("INSERT INTO app.identity_verification_holds (id, verification_id, case_reference, approved_by) VALUES ($1, $2, 'x', 'y')")
        .bind(Uuid::new_v4())
        .bind(ids[1])
        .execute(&app)
        .await;
    assert!(placed.is_err(), "the API role must not place holds");
    let released = sqlx::query(
        "UPDATE app.identity_verification_holds SET released_at = now(), released_by = 'x'",
    )
    .execute(&app)
    .await;
    assert!(released.is_err(), "the API role must not release holds");
    let read: Result<i64, _> =
        sqlx::query_scalar("SELECT count(*) FROM app.identity_verification_holds")
            .fetch_one(&app)
            .await;
    assert!(read.is_err(), "the API role must not read holds directly");
    let _ = sqlx::query("UPDATE app.identity_verifications SET redacted_at = now()")
        .execute(&app)
        .await;
    let untouched: bool = sqlx::query_scalar(
        "SELECT redacted_at IS NULL FROM app.identity_verifications WHERE id = $1",
    )
    .bind(ids[1])
    .fetch_one(&migrator)
    .await
    .unwrap();
    assert!(untouched);
}

#[tokio::test]
async fn request_deletion_is_scoped_hold_aware_and_picked_up_by_the_job() {
    let (Some(app), Some(migrator)) = (testing::pool().await, testing::migration_pool().await)
    else {
        return;
    };
    let store = PostgresVerificationStore::new(app.clone());
    let now = Utc::now().trunc_subsecs(0);
    let account_a = testing::signed_up_account(&app).await;
    let account_b = testing::signed_up_account(&app).await;
    let account_c = testing::signed_up_account(&app).await;

    let free = seed_check(&app, account_a, now, Some(now)).await;
    let held = seed_check(&app, account_a, now, Some(now)).await;
    let other = seed_check(&app, account_b, now, Some(now)).await;
    let hold_id = place_hold(&migrator, held).await;

    let requested_at = |id: Uuid| {
        let migrator = migrator.clone();
        async move {
            let at: Option<DateTime<Utc>> = sqlx::query_scalar(
                "SELECT deletion_requested_at FROM app.identity_verifications WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&migrator)
            .await
            .unwrap();
            at
        }
    };

    let before = due_set(&store, 30, 1095).await;
    assert!(!before.contains(&free) && !before.contains(&other));

    let got = store.request_deletion(account_a).await.unwrap();
    let flags: HashMap<Uuid, bool> = got.iter().map(|item| (item.id, item.held)).collect();
    assert_eq!(got.len(), 2);
    assert_eq!(flags.get(&free), Some(&false));
    assert_eq!(flags.get(&held), Some(&true));
    assert!(!flags.contains_key(&other));
    assert!(requested_at(free).await.is_some() && requested_at(held).await.is_some());
    assert!(requested_at(other).await.is_none());

    let due = due_set(&store, 30, 1095).await;
    assert!(due.contains(&free));
    assert!(!due.contains(&held));
    assert!(!due.contains(&other));

    let first_request = requested_at(free).await;
    store.request_deletion(account_a).await.unwrap();
    assert_eq!(requested_at(free).await, first_request);

    store.mark_redacted(free).await.unwrap();
    let again = store.request_deletion(account_a).await.unwrap();
    assert_eq!(again.len(), 1);
    assert!(again[0].id == held && again[0].held);

    release_hold(&migrator, hold_id).await;
    assert!(due_set(&store, 30, 1095).await.contains(&held));

    assert!(store.request_deletion(account_c).await.unwrap().is_empty());

    let _ = sqlx::query("SELECT * FROM app.request_identity_data_deletion()")
        .execute(&app)
        .await;
    assert!(requested_at(other).await.is_none());
}
