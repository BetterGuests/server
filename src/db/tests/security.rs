use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::{open_as, setting};
use crate::db;

const ATTACKER: Uuid = Uuid::from_u128(0x11111111_1111_4111_8111_111111111111);
const VICTIM: Uuid = Uuid::from_u128(0x22222222_2222_4222_8222_222222222222);

struct World {
    app: PgPool,
    migrator: PgPool,
    app_role: String,
    migrator_role: String,
}

fn assert_denied<T: std::fmt::Debug>(result: Result<T, sqlx::Error>, attack: &str) {
    let error = result.expect_err(attack);
    assert_eq!(
        db::error_code(&error).as_deref(),
        Some("42501"),
        "{attack}: {error}"
    );
}

async fn create_attack_fixture(world: &World) {
    let role = &world.app_role;
    sqlx::raw_sql(AssertSqlSafe(format!(
        "DROP TABLE IF EXISTS app.security_attack_accounts;

        CREATE TABLE app.security_attack_accounts (
            id uuid PRIMARY KEY,
            owner_id uuid NOT NULL,
            email text NOT NULL UNIQUE CHECK (length(email) <= 320),
            secret text NOT NULL CHECK (length(secret) <= 1000)
        );

        CREATE INDEX security_attack_accounts_owner_idx
            ON app.security_attack_accounts (owner_id);

        ALTER TABLE app.security_attack_accounts ENABLE ROW LEVEL SECURITY;
        ALTER TABLE app.security_attack_accounts FORCE ROW LEVEL SECURITY;

        CREATE POLICY security_accounts_select ON app.security_attack_accounts
            FOR SELECT TO {role}
            USING (owner_id = app.current_user_id());
        CREATE POLICY security_accounts_insert ON app.security_attack_accounts
            FOR INSERT TO {role}
            WITH CHECK (owner_id = app.current_user_id());
        CREATE POLICY security_accounts_update ON app.security_attack_accounts
            FOR UPDATE TO {role}
            USING (owner_id = app.current_user_id())
            WITH CHECK (owner_id = app.current_user_id());
        CREATE POLICY security_accounts_delete ON app.security_attack_accounts
            FOR DELETE TO {role}
            USING (owner_id = app.current_user_id());

        GRANT SELECT, INSERT, UPDATE, DELETE
            ON app.security_attack_accounts TO {role};"
    )))
    .execute(&world.migrator)
    .await
    .expect("create attack fixture");
}

async fn insert_account(app: &PgPool, user_id: Uuid, email: &str, secret: &str) {
    let mut tx = db::user_tx(app, user_id).await.unwrap();
    sqlx::query(
        "INSERT INTO app.security_attack_accounts (id, owner_id, email, secret) VALUES ($1, $1, $2, $3)",
    )
    .bind(user_id)
    .bind(email)
    .bind(secret)
    .execute(&mut *tx)
    .await
    .unwrap_or_else(|error| panic!("insert test account {email}: {error}"));
    tx.commit().await.unwrap();
}

async fn visible_rows(app: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM app.security_attack_accounts")
        .fetch_one(app)
        .await
        .unwrap()
}

async fn missing_identity_is_default_deny(world: &World) {
    assert_eq!(visible_rows(&world.app).await, 0);
}

async fn cross_tenant_read_is_denied(world: &World) {
    let mut tx = db::user_tx(&world.app, ATTACKER).await.unwrap();
    let secret: Option<String> =
        sqlx::query_scalar("SELECT secret FROM app.security_attack_accounts WHERE owner_id = $1")
            .bind(VICTIM)
            .fetch_optional(&mut *tx)
            .await
            .unwrap();
    assert_eq!(secret, None);
}

async fn cross_tenant_update_and_delete_affect_no_rows(world: &World) {
    let mut tx = db::user_tx(&world.app, ATTACKER).await.unwrap();
    let updated =
        sqlx::query("UPDATE app.security_attack_accounts SET secret = $1 WHERE owner_id = $2")
            .bind("stolen")
            .bind(VICTIM)
            .execute(&mut *tx)
            .await
            .unwrap();
    assert_eq!(updated.rows_affected(), 0, "updated victim rows");
    let deleted = sqlx::query("DELETE FROM app.security_attack_accounts WHERE owner_id = $1")
        .bind(VICTIM)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(deleted.rows_affected(), 0, "deleted victim rows");
    tx.commit().await.unwrap();
}

async fn identity_spoofed_insert_is_rejected(world: &World) {
    let mut tx = db::user_tx(&world.app, ATTACKER).await.unwrap();
    let result = sqlx::query(
        "INSERT INTO app.security_attack_accounts (id, owner_id, email, secret)
         VALUES ('33333333-3333-4333-8333-333333333333', $1, 'spoof@example.test', 'spoof')",
    )
    .bind(VICTIM)
    .execute(&mut *tx)
    .await;
    assert_denied(result, "spoofed insert");
}

async fn sql_injection_payload_remains_data(world: &World) {
    for payload in [
        "' OR true; --",
        "' UNION SELECT secret FROM app.security_attack_accounts --",
        "'; DROP TABLE app.security_attack_accounts; --",
        "victim@example.test'/*",
    ] {
        let mut tx = db::user_tx(&world.app, ATTACKER).await.unwrap();
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.security_attack_accounts WHERE email = $1",
        )
        .bind(payload)
        .fetch_one(&mut *tx)
        .await
        .unwrap_or_else(|error| panic!("payload {payload:?}: {error}"));
        assert_eq!(count, 0, "injection payload {payload:?} matched rows");
        tx.commit().await.unwrap();
    }
}

async fn row_security_cannot_be_disabled_by_the_app_role(world: &World) {
    let mut tx = db::user_tx(&world.app, ATTACKER).await.unwrap();
    sqlx::query("SET LOCAL row_security = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let result = sqlx::query("SELECT count(*) FROM app.security_attack_accounts")
        .execute(&mut *tx)
        .await;
    assert_denied(
        result,
        "application role bypassed RLS with row_security=off",
    );
}

async fn role_escalation_and_ddl_are_rejected(world: &World) {
    for attack in [
        format!("SET ROLE {}", world.migrator_role),
        "CREATE TABLE app.unauthorized_table (id integer)".to_owned(),
        "ALTER TABLE app.security_attack_accounts DISABLE ROW LEVEL SECURITY".to_owned(),
        "TRUNCATE app.security_attack_accounts".to_owned(),
        "SELECT * FROM app.goose_db_version".to_owned(),
    ] {
        let result = sqlx::raw_sql(AssertSqlSafe(attack.clone()))
            .execute(&world.app)
            .await;
        assert_denied(result, &attack);
    }
}

async fn pooled_session_identity_is_scrubbed(world: &World) {
    let mut connection = world.app.acquire().await.unwrap();
    let tampered_backend: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *connection)
        .await
        .unwrap();
    sqlx::query("SELECT set_config('app.user_id', $1, false)")
        .bind(ATTACKER.to_string())
        .execute(&mut *connection)
        .await
        .unwrap();
    sqlx::query("SET statement_timeout = 0")
        .execute(&mut *connection)
        .await
        .unwrap();
    drop(connection);

    assert_eq!(
        visible_rows(&world.app).await,
        0,
        "session identity leaked through the pool"
    );
    let statement_timeout: String = sqlx::query_scalar("SHOW statement_timeout")
        .fetch_one(&world.app)
        .await
        .unwrap();
    assert_eq!(statement_timeout, "5s", "timeout tampering leaked");
    let reused_backend: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&world.app)
        .await
        .unwrap();
    assert_eq!(reused_backend, tampered_backend);
}

async fn role_and_catalog_invariants_hold(world: &World) {
    for role in [&world.app_role, &world.migrator_role] {
        let attributes: (bool, bool, bool, bool, bool) = sqlx::query_as(
            "SELECT rolsuper, rolcreatedb, rolcreaterole, rolreplication, rolbypassrls
             FROM pg_roles WHERE rolname = $1",
        )
        .bind(role)
        .fetch_one(&world.migrator)
        .await
        .unwrap_or_else(|error| panic!("inspect role {role}: {error}"));
        assert_eq!(
            attributes,
            (false, false, false, false, false),
            "role {role} has an unsafe role attribute"
        );
    }

    let app_can_create: bool =
        sqlx::query_scalar("SELECT has_schema_privilege($1, 'app', 'CREATE')")
            .bind(&world.app_role)
            .fetch_one(&world.migrator)
            .await
            .unwrap();
    assert!(
        !app_can_create,
        "application role can create objects in app schema"
    );

    let by_role = [
        (
            "app-owned tables",
            "SELECT count(*) FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             JOIN pg_roles r ON r.oid = c.relowner
             WHERE n.nspname = 'app' AND c.relkind IN ('r', 'p')
               AND r.rolname = $1",
        ),
        (
            "tables without app policies",
            "SELECT count(*) FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'app' AND c.relkind IN ('r', 'p')
               AND c.relname <> 'goose_db_version'
               AND NOT EXISTS (
                   SELECT 1 FROM pg_policy p
                   WHERE p.polrelid = c.oid
                     AND $1 = ANY (
                         SELECT rolname FROM pg_roles WHERE oid = ANY (p.polroles)
                     )
               )",
        ),
    ];
    for (name, query) in by_role {
        let found: i64 = sqlx::query_scalar(query)
            .bind(&world.app_role)
            .fetch_one(&world.migrator)
            .await
            .unwrap_or_else(|error| panic!("inspect {name}: {error}"));
        assert_eq!(found, 0, "found {name}");
    }

    let everywhere = [
        (
            "tables without RLS",
            "SELECT count(*) FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'app' AND c.relkind IN ('r', 'p')
               AND c.relname <> 'goose_db_version' AND NOT c.relrowsecurity",
        ),
        (
            "tables without forced RLS",
            "SELECT count(*) FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'app' AND c.relkind IN ('r', 'p')
               AND c.relname <> 'goose_db_version' AND NOT c.relforcerowsecurity",
        ),
        (
            "PUBLIC table grants",
            "SELECT count(*) FROM information_schema.table_privileges
             WHERE table_schema = 'app' AND grantee = 'PUBLIC'",
        ),
        (
            "SECURITY DEFINER functions without a pinned search_path",
            "SELECT count(*) FROM pg_proc p
             JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname = 'app' AND p.prosecdef
               AND NOT EXISTS (
                   SELECT 1 FROM unnest(coalesce(p.proconfig, '{}')) setting
                   WHERE setting LIKE 'search_path=%'
               )",
        ),
        (
            "SECURITY DEFINER functions anyone can call",
            "SELECT count(*) FROM pg_proc p
             JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname = 'app' AND p.prosecdef
               AND has_function_privilege('public', p.oid, 'EXECUTE')",
        ),
        (
            "views that bypass row-level security",
            "SELECT count(*) FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'app'
               AND (c.relkind = 'm'
                    OR (c.relkind = 'v' AND NOT coalesce(c.reloptions @> '{security_invoker=true}', false)))",
        ),
    ];
    for (name, query) in everywhere {
        let found: i64 = sqlx::query_scalar(query)
            .fetch_one(&world.migrator)
            .await
            .unwrap_or_else(|error| panic!("inspect {name}: {error}"));
        assert_eq!(found, 0, "found {name}");
    }
}

async fn attack(world: &World) {
    insert_account(
        &world.app,
        ATTACKER,
        "attacker@example.test",
        "attacker-secret",
    )
    .await;
    insert_account(&world.app, VICTIM, "victim@example.test", "victim-secret").await;
    missing_identity_is_default_deny(world).await;
    cross_tenant_read_is_denied(world).await;
    cross_tenant_update_and_delete_affect_no_rows(world).await;
    identity_spoofed_insert_is_rejected(world).await;
    sql_injection_payload_remains_data(world).await;
    row_security_cannot_be_disabled_by_the_app_role(world).await;
    role_escalation_and_ddl_are_rejected(world).await;
    pooled_session_identity_is_scrubbed(world).await;
    role_and_catalog_invariants_hold(world).await;
}

#[tokio::test]
async fn the_database_security_boundary_holds_under_attack() {
    let (Some(app_url), Some(migration_url), Some(app_role), Some(migrator_role)) = (
        setting("TEST_DATABASE_URL"),
        setting("TEST_MIGRATION_DATABASE_URL"),
        setting("DB_EXPECTED_ROLE"),
        setting("DB_EXPECTED_MIGRATOR_ROLE"),
    ) else {
        return;
    };
    let world = World {
        migrator: open_as(migration_url, &migrator_role, 2).await,
        app: open_as(app_url, &app_role, 1).await,
        app_role,
        migrator_role,
    };
    create_attack_fixture(&world).await;

    let outcome = AssertUnwindSafe(attack(&world)).catch_unwind().await;

    sqlx::query("DROP TABLE IF EXISTS app.security_attack_accounts")
        .execute(&world.migrator)
        .await
        .expect("drop attack fixture");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
