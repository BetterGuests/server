use std::sync::Arc;

use async_trait::async_trait;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::db;
use crate::notifications::{
    Alert, Error, Journey, JourneyStore, Posted, PostgresNotificationStore, ThreadNote,
};
use crate::proofs::{PostgresProofStore, ProofService};

pub static TEAM_ALERT_QUEUE: Mutex<()> = Mutex::const_new(());

pub fn proof_service(pool: PgPool) -> Arc<ProofService> {
    Arc::new(ProofService::new(
        Arc::new(PostgresProofStore::new(pool)),
        None,
    ))
}

pub struct OwnJourneys {
    store: PostgresNotificationStore,
    host: Uuid,
}

impl OwnJourneys {
    pub fn new(pool: PgPool, host: Uuid) -> Self {
        Self {
            store: PostgresNotificationStore::new(pool),
            host,
        }
    }
}

#[async_trait]
impl JourneyStore for OwnJourneys {
    async fn journeys(&self, mut after: Uuid, limit: i32) -> Result<Vec<Journey>, Error> {
        let wanted = usize::try_from(limit).unwrap_or_default();
        let mut own = Vec::new();
        loop {
            let page = self.store.journeys(after, limit).await?;
            let Some(last) = page.last() else {
                return Ok(own);
            };
            after = last.booking_id;
            own.extend(
                page.into_iter()
                    .filter(|journey| journey.host_id == self.host),
            );
            if own.len() >= wanted {
                own.truncate(wanted);
                return Ok(own);
            }
        }
    }

    async fn deliver_alert(
        &self,
        booking_id: Uuid,
        notification_id: Uuid,
        alert: &Alert,
    ) -> Result<bool, Error> {
        self.store
            .deliver_alert(booking_id, notification_id, alert)
            .await
    }

    async fn post_note(
        &self,
        booking_id: Uuid,
        message_id: Uuid,
        conversation_id: Uuid,
        note: &ThreadNote,
    ) -> Result<Option<Posted>, Error> {
        self.store
            .post_note(booking_id, message_id, conversation_id, note)
            .await
    }
}

fn database_url(variable: &str, value: Option<String>) -> String {
    value.filter(|url| !url.is_empty()).unwrap_or_else(|| {
        panic!("{variable} is not set, so this database test did not run; use cargo run --bin dev -- test")
    })
}

async fn connect(variable: &str) -> Option<PgPool> {
    let url = database_url(variable, std::env::var(variable).ok());
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .unwrap_or_else(|error| panic!("connect using {variable}: {error}"));
    Some(pool)
}

pub async fn pool() -> Option<PgPool> {
    connect("TEST_DATABASE_URL").await
}

pub async fn superuser_pool() -> Option<PgPool> {
    connect("TEST_SUPERUSER_DATABASE_URL").await
}

pub async fn migration_pool() -> Option<PgPool> {
    connect("TEST_MIGRATION_DATABASE_URL").await
}

pub async fn sign_up(pool: &PgPool, account_id: Uuid) {
    let mut tx = db::user_tx(pool, account_id).await.expect("begin sign up");
    sqlx::query(
        "INSERT INTO app.accounts (id, clerk_user_id) VALUES ($1, $2) ON CONFLICT (id) DO NOTHING",
    )
    .bind(account_id)
    .bind(format!("user_test_{account_id}"))
    .execute(&mut *tx)
    .await
    .expect("sign up test account");
    tx.commit().await.expect("commit sign up");
}

pub async fn signed_up_account(pool: &PgPool) -> Uuid {
    let account_id = Uuid::new_v4();
    sign_up(pool, account_id).await;
    account_id
}

pub fn unique_street_code() -> String {
    Uuid::new_v4()
        .to_string()
        .chars()
        .map(|character| match character.to_digit(10) {
            Some(digit) => char::from(b'g' + digit as u8),
            None => character,
        })
        .collect()
}

#[test]
fn a_database_test_without_a_database_fails_instead_of_passing() {
    for missing in [None, Some(String::new())] {
        let outcome = std::panic::catch_unwind(|| database_url("TEST_DATABASE_URL", missing));
        let message = *outcome.unwrap_err().downcast::<String>().unwrap();
        assert!(
            message.contains("TEST_DATABASE_URL is not set"),
            "{message}"
        );
    }
    let given = Some("postgres://127.0.0.1/test".to_owned());
    assert_eq!(
        database_url("TEST_DATABASE_URL", given),
        "postgres://127.0.0.1/test"
    );
}
