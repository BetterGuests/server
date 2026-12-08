use super::{open_as, setting};
use crate::db;
use crate::logging::captured::Captured;

#[tokio::test]
async fn slow_queries_are_logged_with_their_sql_and_never_their_arguments() {
    let (Some(url), Some(role)) = (setting("TEST_DATABASE_URL"), setting("DB_EXPECTED_ROLE"))
    else {
        return;
    };
    let pool = open_as(url, &role, 1).await;
    let captured = Captured::default();
    let guard = captured.install();
    let slow = "SELECT $1::text,\n    pg_sleep(0.25)";
    let failing = "SELECT 1 / length(pg_sleep(0.25)::text) WHERE $1::text <> ''";
    sqlx::query("SELECT $1::text")
        .bind("quick-argument")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(slow)
        .bind("private-argument")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(failing)
        .bind("private-argument")
        .execute(&pool)
        .await
        .expect_err("division by zero");
    drop(guard);

    let lines = captured.lines("Slow query");
    let logged: Vec<&str> = lines
        .iter()
        .filter_map(|line| line["sql"].as_str())
        .collect();
    assert_eq!(logged, [slow, failing]);
    for line in &lines {
        assert_eq!(line["level"], "warn");
        assert!(
            line["duration"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
        assert!(!line.to_string().contains("private-argument"), "{line}");
    }
}

#[tokio::test]
async fn pool_stats_count_acquired_idle_total_and_maximum_connections() {
    let (Some(url), Some(role)) = (setting("TEST_DATABASE_URL"), setting("DB_EXPECTED_ROLE"))
    else {
        return;
    };
    let pool = open_as(url, &role, 2).await;
    let held = [pool.acquire().await.unwrap(), pool.acquire().await.unwrap()];
    let captured = Captured::default();
    let guard = captured.install();
    db::log_pool_stats(&pool);
    drop(guard);
    drop(held);

    let lines = captured.lines("Database pool stats");
    let [line] = lines.as_slice() else {
        panic!("expected one line, got {lines:?}");
    };
    assert_eq!(line["acquired_conns"], 2);
    assert_eq!(line["idle_conns"], 0);
    assert_eq!(line["total_conns"], 2);
    assert_eq!(line["max_conns"], 2);
}
