use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use uuid::Uuid;

use super::matcher::{loaded_matcher, test_file};
use crate::identity::{
    AccountName, BIOMETRIC_POLICY_VERSION, DocumentType, Error, FaceMatchStatus, Issuer,
    LicenseFacts, Objects, PassportFacts, PostgresStore, Reader, Service, Side, State,
};
use crate::testing;

#[derive(Default)]
struct Bucket {
    objects: std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>,
}

#[async_trait]
impl Objects for Bucket {
    async fn write(&self, key: &str, _: &str, data: &[u8]) -> anyhow::Result<()> {
        self.objects
            .lock()
            .expect("objects")
            .insert(key.to_owned(), data.to_vec());
        Ok(())
    }

    async fn read(&self, key: &str, _: i64) -> anyhow::Result<Vec<u8>> {
        self.objects
            .lock()
            .expect("objects")
            .get(key)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no such object"))
    }

    async fn remove(&self, key: &str) -> anyhow::Result<()> {
        self.objects.lock().expect("objects").remove(key);
        Ok(())
    }
}

struct Unreadable;

#[async_trait]
impl Reader for Unreadable {
    async fn read_license(&self, _: &[u8]) -> Result<LicenseFacts, Error> {
        Err(Error::Unreadable)
    }

    async fn read_passport(&self, _: &[u8]) -> Result<PassportFacts, Error> {
        Err(Error::Unreadable)
    }
}

#[tokio::test]
async fn a_real_comparison_reaches_the_reviewer_through_the_service() {
    let (Some(pool), Some(admin)) = (testing::pool().await, testing::superuser_pool().await) else {
        return;
    };
    let Some(matcher) = loaded_matcher().await else {
        return;
    };
    let guest = testing::signed_up_account(&pool).await;
    let reviewer = testing::signed_up_account(&pool).await;
    sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
        .bind(reviewer)
        .bind(format!("{reviewer}@team.test"))
        .execute(&admin)
        .await
        .expect("make admin");

    let outcome = tokio::spawn(review_a_real_comparison(
        pool.clone(),
        matcher,
        guest,
        reviewer,
    ))
    .await;

    sqlx::query("DELETE FROM app.admin_accounts WHERE account_id = $1")
        .bind(reviewer)
        .execute(&admin)
        .await
        .expect("remove admin");
    let (status, score) = outcome.expect("review");
    assert_eq!(status, FaceMatchStatus::Compared);
    assert!((score - 0.873).abs() <= 0.02, "score {score:.3}");
}

async fn review_a_real_comparison(
    pool: sqlx::PgPool,
    matcher: crate::face_match::Matcher,
    guest: Uuid,
    reviewer: Uuid,
) -> (FaceMatchStatus, f64) {
    let service = Service::new(
        Arc::new(PostgresStore::new(pool)),
        Some(Arc::new(Bucket::default())),
        Some(Arc::new(Unreadable)),
    )
    .with_face_comparer(Arc::new(matcher), vec!["CA".to_owned()]);
    let started = service
        .start(guest, true, BIOMETRIC_POLICY_VERSION, "CA")
        .await
        .expect("start");
    for (side, file) in [
        (Side::Passport, "drawn_a.png"),
        (Side::Selfie, "drawn_b.png"),
    ] {
        service
            .upload(
                guest,
                started.session.id,
                DocumentType::Passport,
                side,
                Bytes::from(test_file(file)),
                None,
            )
            .await
            .unwrap_or_else(|error| panic!("{side}: {error}"));
    }
    let submitted = service
        .submit(
            guest,
            started.session.id,
            Issuer::default(),
            AccountName::default(),
        )
        .await
        .expect("submit");
    assert_eq!(submitted.state, State::ManualReview);
    let item = service
        .review_item(reviewer, started.session.id)
        .await
        .expect("review");
    let found = item.face_match.expect("face match");
    (found.status, found.score.expect("score"))
}
