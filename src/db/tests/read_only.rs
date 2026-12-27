use std::time::Duration;

use uuid::Uuid;

use crate::db;

#[tokio::test]
async fn a_read_only_connection_reads_and_cannot_write_even_after_reuse() {
    let url = std::env::var("TEST_DATABASE_URL").unwrap_or_default();
    if url.is_empty() {
        return;
    }
    let mut config = db::Config::from_lookup(|name| match name {
        "DATABASE_URL" => url.clone(),
        "DB_EXPECTED_ROLE" => "unknown".to_owned(),
        _ => String::new(),
    })
    .unwrap();
    config.max_connections = 1;
    config.connect_timeout = Duration::from_secs(10);
    if let Err(db::OpenError::UnexpectedRole { got, .. }) = db::open(&config).await {
        config.expected_role = got;
    }
    let pool = db::open_read_only(&config).await.unwrap();
    for _ in 0..2 {
        let mut tx = db::user_tx(&pool, Uuid::new_v4()).await.unwrap();
        let read: i32 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(read, 1);
        let refused = sqlx::query("DELETE FROM app.host_pms_connections")
            .execute(&mut *tx)
            .await
            .expect_err("a read-only connection wrote");
        assert_eq!(db::error_code(&refused).as_deref(), Some("25006"));
        tx.rollback().await.unwrap();
    }
}
