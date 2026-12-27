use sqlx::PgConnection;

use super::database::Rows;
use super::*;
use crate::testing;

const SCHEMA: &str = "
    SELECT 'function ' || p.oid::regprocedure || pg_get_functiondef(p.oid) || coalesce(p.proacl::text, '')
    FROM pg_proc p WHERE p.pronamespace = 'app'::regnamespace AND p.prokind = 'f'
    UNION ALL
    SELECT 'table ' || c.relname || c.relrowsecurity || c.relforcerowsecurity || coalesce(c.relacl::text, '')
    FROM pg_class c WHERE c.relnamespace = 'app'::regnamespace AND c.relkind = 'r'
    UNION ALL
    SELECT 'column ' || c.relname || '.' || a.attname || ' ' || format_type(a.atttypid, a.atttypmod) || a.attnotnull
           || coalesce(pg_get_expr(d.adbin, d.adrelid), '')
    FROM pg_attribute a
    JOIN pg_class c ON c.oid = a.attrelid
    LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
    WHERE c.relnamespace = 'app'::regnamespace AND c.relkind = 'r' AND a.attnum > 0 AND NOT a.attisdropped
    UNION ALL
    SELECT 'constraint ' || o.conrelid::regclass || o.conname || pg_get_constraintdef(o.oid)
    FROM pg_constraint o WHERE o.connamespace = 'app'::regnamespace
    UNION ALL
    SELECT 'index ' || i.indexdef FROM pg_indexes i WHERE i.schemaname = 'app'
    UNION ALL
    SELECT 'trigger ' || pg_get_triggerdef(t.oid)
    FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid
    WHERE c.relnamespace = 'app'::regnamespace AND NOT t.tgisinternal
    UNION ALL
    SELECT 'policy ' || y::text FROM pg_policies y WHERE y.schemaname = 'app'
    ORDER BY 1";

const PLACES_AND_SENDS: &str =
    include_str!("../../../../db/migrations/00132_repull_places_and_sends.sql");
const SITE_BOOKING_PROOF: &str =
    include_str!("../../../../db/migrations/00136_site_booking_proof.sql");
const FEE_WITHOUT_CLEANING: &str =
    include_str!("../../../../db/migrations/00137_fee_without_cleaning.sql");
const HOSPITABLE_SITE_BOOKINGS: &str =
    include_str!("../../../../db/migrations/00138_hospitable_site_bookings.sql");

fn halves(migration: &str) -> (String, String) {
    let migration = migration
        .replace("__APP_ROLE__", "betterguests_app")
        .replace("__MIGRATOR_ROLE__", "betterguests_migrator");
    let (up, down) = migration.split_once("-- +goose Down").expect("a way back");
    (up.to_owned(), down.to_owned())
}

async fn schema(connection: &mut PgConnection) -> Vec<String> {
    sqlx::query_scalar(SCHEMA)
        .fetch_all(connection)
        .await
        .expect("read the schema")
}

async fn run(connection: &mut PgConnection, sql: &str) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(connection)
        .await
        .map(drop)
}

#[tokio::test]
async fn the_repull_migration_goes_down_and_up_again_cleanly() {
    let Some(rows) = Rows::start().await else {
        return;
    };
    let place = rows.store.claim_place(rows.listing_id).await.unwrap();
    let closed = DateRange {
        starts_on: day(10),
        ends_on: day(12),
    };
    rows.store
        .replace_blocks(&place.unwrap(), &[closed])
        .await
        .unwrap();
    let refused = rows
        .booking(
            "requested",
            DateRange {
                starts_on: day(30),
                ends_on: day(33),
            },
        )
        .await;
    rows.store.save_send(refused).await.unwrap();
    let SendClaim::Yes(send) = rows.store.claim_send(refused).await.unwrap() else {
        panic!("not claimed");
    };
    rows.store.record_refused(&send, "taken").await.unwrap();
    let migrator = testing::migration_pool().await.expect("migration database");
    let (up, down) = halves(PLACES_AND_SENDS);
    let (proof_up, proof_down) = halves(SITE_BOOKING_PROOF);
    let (cleaning_up, cleaning_down) = halves(FEE_WITHOUT_CLEANING);
    let (hospitable_up, hospitable_down) = halves(HOSPITABLE_SITE_BOOKINGS);
    let mut tx = migrator.begin().await.unwrap();
    run(&mut tx, "TRUNCATE app.repull_sends").await.unwrap();
    let newest = schema(&mut tx).await;
    run(&mut tx, &hospitable_down)
        .await
        .expect("Hospitable down");
    let before_hospitable = schema(&mut tx).await;
    run(&mut tx, &cleaning_down).await.expect("cleaning down");
    let before_cleaning = schema(&mut tx).await;
    run(&mut tx, &proof_down).await.expect("proof down");
    let with = schema(&mut tx).await;
    run(&mut tx, &down).await.expect("down");
    let without = schema(&mut tx).await;
    assert!(with.iter().any(|item| item.contains("repull")));
    assert!(!without.iter().any(|item| item.contains("repull")));
    let left_behind: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.listing_calendar_blocks WHERE listing_id = $1",
    )
    .bind(rows.listing_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(left_behind, 0, "Repull dates must not turn into host dates");
    let label: String = sqlx::query_scalar(
        "SELECT cancelled_by FROM app.booking_cancellations WHERE booking_id = $1",
    )
    .bind(refused)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(label, "team", "a label the older server knows");
    run(&mut tx, &up).await.expect("up again");
    assert_eq!(schema(&mut tx).await, with);
    run(&mut tx, &proof_up).await.expect("proof up again");
    assert_eq!(schema(&mut tx).await, before_cleaning);
    run(&mut tx, &cleaning_up).await.expect("cleaning up again");
    assert_eq!(schema(&mut tx).await, before_hospitable);
    run(&mut tx, &hospitable_up)
        .await
        .expect("Hospitable up again");
    assert_eq!(schema(&mut tx).await, newest);
    run(&mut tx, &hospitable_down)
        .await
        .expect("Hospitable down again");
    run(&mut tx, &cleaning_down)
        .await
        .expect("cleaning down again");
    run(&mut tx, &proof_down).await.expect("proof down again");
    run(&mut tx, &down).await.expect("down again");
    assert_eq!(schema(&mut tx).await, without);
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn undoing_the_repull_migration_refuses_to_destroy_send_records() {
    let Some(rows) = Rows::start().await else {
        return;
    };
    let dates = DateRange {
        starts_on: day(30),
        ends_on: day(33),
    };
    let booking_id = rows.booking("requested", dates).await;
    rows.store.save_send(booking_id).await.unwrap();
    let migrator = testing::migration_pool().await.expect("migration database");
    let mut tx = migrator.begin().await.unwrap();
    let refused = run(&mut tx, &halves(PLACES_AND_SENDS).1)
        .await
        .expect_err("live records must stop the undo")
        .to_string();
    assert!(refused.contains("were sent to Repull"), "{refused}");
    tx.rollback().await.unwrap();
}
