use sqlx::PgPool;
use uuid::Uuid;

use crate::{db, testing};

async fn insert_bare_account(pool: &PgPool, account_id: Uuid) -> Result<(), sqlx::Error> {
    let mut tx = db::user_tx(pool, account_id).await?;
    sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

#[tokio::test]
async fn an_account_without_a_sign_up_cannot_be_created() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let error = insert_bare_account(&pool, Uuid::new_v4())
        .await
        .expect_err("an account with no sign-up was created");
    assert!(error.to_string().contains("needs a sign-up"), "{error}");
}

#[tokio::test]
async fn ensuring_an_existing_signed_up_account_still_works() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let account_id = testing::signed_up_account(&pool).await;
    insert_bare_account(&pool, account_id)
        .await
        .expect("ensuring a signed-up account should be a no-op");
    let mut tx = db::user_tx(&pool, account_id).await.unwrap();
    let clerk_user_id: String =
        sqlx::query_scalar("SELECT clerk_user_id FROM app.accounts WHERE id = $1")
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(clerk_user_id, format!("user_test_{account_id}"));
}

async fn queue_team_alerts_without_keeping_them(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT count(*) FROM app.queue_team_alerts()")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
        .execute(&mut *tx)
        .await?;
    tx.rollback().await
}

#[tokio::test]
async fn team_alerts_still_work_for_an_admin_granted_before_signing_up() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let Some(migrator) = testing::migration_pool().await else {
        return;
    };
    let admin_id = Uuid::new_v4();
    sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
        .bind(admin_id)
        .bind(format!("{admin_id}@example.test"))
        .execute(&migrator)
        .await
        .unwrap();
    let alerts = queue_team_alerts_without_keeping_them(&pool).await;
    sqlx::query("DELETE FROM app.admin_accounts WHERE account_id = $1")
        .bind(admin_id)
        .execute(&migrator)
        .await
        .unwrap();
    alerts.expect("team alerts broke for an admin with no account yet");
}
