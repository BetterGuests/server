use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use futures_util::FutureExt;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use url::Url;
use uuid::Uuid;

use super::setting;
use crate::db::migrate;

struct Drill {
    superuser_url: String,
    migration_url: String,
    app_role: String,
    migrator_role: String,
}

fn url_for_database(url: &str, database: &str) -> String {
    let mut parsed = Url::parse(url).expect("database URL");
    assert!(
        matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
        "the restore drill only creates databases on this machine"
    );
    parsed.set_path(database);
    parsed.into()
}

fn bootstrap_without_role_changes() -> String {
    let mut inside_role_change = false;
    let mut kept = String::new();
    for line in include_str!("../../../db/bootstrap/001_roles_and_schema.sql").lines() {
        inside_role_change |= line.starts_with("ALTER ROLE");
        if !inside_role_change {
            kept.push_str(line);
            kept.push('\n');
        }
        if line.trim_end().ends_with(';') {
            inside_role_change = false;
        }
    }
    kept.push_str("CREATE EXTENSION IF NOT EXISTS btree_gist WITH SCHEMA app;\n");
    kept
}

async fn prepare(drill: &Drill) {
    let mut superuser = PgConnection::connect(&drill.superuser_url).await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(bootstrap_without_role_changes()))
        .execute(&mut superuser)
        .await
        .expect("bootstrap the drill database");
    superuser.close().await.unwrap();

    let mut migrator = PgConnection::connect(&drill.migration_url).await.unwrap();
    let all = migrate::migrations(&drill.app_role, &drill.migrator_role).unwrap();
    migrate::up(&mut migrator, &all)
        .await
        .expect("migrate the drill database");
    migrator.close().await.unwrap();
}

fn script(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("scripts")
        .join(name)
}

fn succeed(command: &mut Command) {
    let Output {
        status,
        stdout,
        stderr,
    } = command.output().expect("run script");
    assert!(
        status.success(),
        "{command:?} failed: {status}\n{}{}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
}

async fn marker_exists(pool: &PgPool, marker: &str) -> bool {
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.accounts WHERE clerk_user_id = $1")
            .bind(marker)
            .fetch_one(pool)
            .await
            .expect("query marker row");
    count > 0
}

async fn back_up_and_restore(drill: &Drill) {
    prepare(drill).await;
    let pool = PgPool::connect(&drill.superuser_url).await.unwrap();
    let marker = format!("backup-test-{}", Uuid::new_v4().simple());
    sqlx::query("INSERT INTO app.accounts (id, clerk_user_id) VALUES (gen_random_uuid(), $1)")
        .bind(&marker)
        .execute(&pool)
        .await
        .expect("insert marker row");

    let backups = tempfile::tempdir().unwrap();
    succeed(
        Command::new(script("backup.sh"))
            .arg(&drill.superuser_url)
            .env("BACKUP_DIR", backups.path()),
    );
    let dumps: Vec<PathBuf> = std::fs::read_dir(backups.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let [dump] = dumps.as_slice() else {
        panic!("expected exactly one backup file, found {dumps:?}");
    };

    sqlx::query("DELETE FROM app.accounts WHERE clerk_user_id = $1")
        .bind(&marker)
        .execute(&pool)
        .await
        .expect("delete marker row");
    assert!(
        !marker_exists(&pool, &marker).await,
        "marker row should be gone before restoring"
    );

    let unconfirmed = Command::new(script("restore.sh"))
        .arg(dump)
        .arg(&drill.superuser_url)
        .env("RESTORE_TARGET", "")
        .output()
        .expect("run restore script");
    assert!(
        !unconfirmed.status.success() && !marker_exists(&pool, &marker).await,
        "an unconfirmed restore ran"
    );

    let target = Url::parse(&drill.superuser_url).unwrap();
    succeed(
        Command::new(script("restore.sh"))
            .arg(dump)
            .arg(&drill.superuser_url)
            .env(
                "RESTORE_TARGET",
                format!(
                    "{}:{}{}",
                    target.host_str().unwrap(),
                    target.port().expect("database port"),
                    target.path()
                ),
            ),
    );
    assert!(
        marker_exists(&pool, &marker).await,
        "marker row was not restored from the backup"
    );
    pool.close().await;
}

#[tokio::test]
async fn a_backup_restores_what_was_deleted() {
    let (Some(superuser_url), Some(migration_url), Some(app_role), Some(migrator_role)) = (
        setting("TEST_SUPERUSER_DATABASE_URL"),
        setting("TEST_MIGRATION_DATABASE_URL"),
        setting("DB_EXPECTED_ROLE"),
        setting("DB_EXPECTED_MIGRATOR_ROLE"),
    ) else {
        return;
    };
    let database = format!("bg_restore_{}", Uuid::new_v4().simple());
    let drill = Drill {
        superuser_url: url_for_database(&superuser_url, &database),
        migration_url: url_for_database(&migration_url, &database),
        app_role,
        migrator_role,
    };
    let mut admin = PgConnection::connect(&superuser_url).await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {database}")))
        .execute(&mut admin)
        .await
        .expect("create the drill database");

    let outcome = AssertUnwindSafe(back_up_and_restore(&drill))
        .catch_unwind()
        .await;

    sqlx::raw_sql(AssertSqlSafe(format!(
        "DROP DATABASE {database} WITH (FORCE)"
    )))
    .execute(&mut admin)
    .await
    .expect("drop the drill database");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
