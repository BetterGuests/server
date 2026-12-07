use anyhow::Context;
use betterguests::{db, deployment, logging};
use sqlx::{Connection, PgConnection};

fn setting(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

fn required(name: &str) -> anyhow::Result<String> {
    let value = setting(name);
    anyhow::ensure!(!value.is_empty(), "{name} is required");
    Ok(value)
}

async fn run() -> anyhow::Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [command] = arguments.as_slice() else {
        anyhow::bail!("usage: migrate <up|status|version>");
    };
    anyhow::ensure!(
        matches!(command.as_str(), "up" | "status" | "version"),
        "unsupported migration command {command:?}"
    );
    let database_url = required("MIGRATION_DATABASE_URL")?;
    let app_role = required("DB_EXPECTED_ROLE")?;
    let migrator_role = required("DB_EXPECTED_MIGRATOR_ROLE")?;
    if command == "up" {
        deployment::allow_migration(setting, &database_url)?;
    }

    let mut connection = PgConnection::connect(&database_url)
        .await
        .context("connect to migration database")?;
    let role: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&mut connection)
        .await
        .context("verify migration role")?;
    anyhow::ensure!(
        role == migrator_role,
        "refusing migrations: expected role {migrator_role:?}, got {role:?}"
    );

    let all = db::migrate::migrations(&app_role, &migrator_role)?;
    match command.as_str() {
        "up" => db::migrate::up(&mut connection, &all).await?,
        "status" => {
            let applied = db::migrate::applied(&mut connection).await?;
            for migration in &all {
                let state = if applied.contains(&migration.version) {
                    "Applied"
                } else {
                    "Pending"
                };
                println!("{state:<8} {}", migration.name);
            }
        }
        _ => {
            let applied = db::migrate::applied(&mut connection).await?;
            println!("{}", applied.last().copied().unwrap_or_default());
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    logging::configure(None);
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = format!("{error:#}"), "Migration command failed");
            std::process::ExitCode::FAILURE
        }
    }
}
