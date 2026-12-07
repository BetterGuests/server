use super::{open_as, setting};

#[tokio::test]
async fn every_foreign_key_has_an_index() {
    let (Some(url), Some(role)) = (
        setting("TEST_MIGRATION_DATABASE_URL"),
        setting("DB_EXPECTED_MIGRATOR_ROLE"),
    ) else {
        return;
    };
    let pool = open_as(url, &role, 1).await;
    let missing: Vec<String> = sqlx::query_scalar(
        "SELECT c.conrelid::regclass::text || ' (' || c.conname || ')'
        FROM pg_constraint c
        WHERE c.contype = 'f' AND c.connamespace = 'app'::regnamespace
          AND NOT EXISTS (
              SELECT 1 FROM pg_index i
              WHERE i.indrelid = c.conrelid
                AND (i.indkey::int2[])[0:cardinality(c.conkey) - 1] @> c.conkey
                AND (i.indkey::int2[])[0:cardinality(c.conkey) - 1] <@ c.conkey)
        ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        missing.is_empty(),
        "foreign keys without an index: {missing:?}"
    );
}
