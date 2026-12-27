mod config;
pub mod migrate;
mod retry;
#[cfg(test)]
mod tests;

use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, Executor, PgPool, Postgres, Transaction};
use uuid::Uuid;

pub use config::Config;
pub use retry::open_with_retry;

pub type Tx = Transaction<'static, Postgres>;

const SLOW_QUERY_THRESHOLD: Duration = Duration::from_millis(200);
const PING_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("invalid database URL: {0}")]
    InvalidUrl(sqlx::Error),
    #[error("connected as an unexpected database role: got {got:?}, expected {expected:?}")]
    UnexpectedRole { got: String, expected: String },
    #[error("connect to database: {0}")]
    Connect(#[from] sqlx::Error),
    #[error("database still unreachable after {attempts} attempts: {last}")]
    Unreachable { attempts: u32, last: Box<OpenError> },
}

pub async fn open(config: &Config) -> Result<PgPool, OpenError> {
    let options = config.url.parse().map_err(OpenError::InvalidUrl)?;
    open_with(config, options).await
}

pub async fn open_read_only(config: &Config) -> Result<PgPool, OpenError> {
    let options: PgConnectOptions = config.url.parse().map_err(OpenError::InvalidUrl)?;
    open_with(
        config,
        options.options([("default_transaction_read_only", "on")]),
    )
    .await
}

async fn open_with(config: &Config, options: PgConnectOptions) -> Result<PgPool, OpenError> {
    let options = options
        .application_name(&config.application_name)
        .log_statements(tracing::log::LevelFilter::Off)
        .log_slow_statements(tracing::log::LevelFilter::Warn, SLOW_QUERY_THRESHOLD);

    let mut pool_options = PgPoolOptions::new()
        .max_connections(config.max_connections)
        .min_connections(config.min_idle_connections)
        .acquire_timeout(config.connect_timeout)
        .max_lifetime(config.max_connection_lifetime)
        .idle_timeout(config.max_connection_idle_time);

    if config.reset_on_release {
        pool_options = pool_options.after_release(|connection, _| {
            Box::pin(async move {
                let reset = tokio::time::timeout(PING_TIMEOUT, connection.execute("RESET ALL"));
                Ok(matches!(reset.await, Ok(Ok(_))))
            })
        });
    } else {
        tracing::warn!(
            "Database connections are not reset on release; use only for local development"
        );
    }

    let pool = pool_options.connect_with(options).await?;
    let role_query = sqlx::query_scalar("SELECT current_user::text").fetch_one(&pool);
    let role: String = tokio::time::timeout(PING_TIMEOUT, role_query)
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;
    if role != config.expected_role {
        pool.close().await;
        return Err(OpenError::UnexpectedRole {
            got: role,
            expected: config.expected_role.clone(),
        });
    }
    Ok(pool)
}

pub async fn user_tx(pool: &PgPool, user_id: Uuid) -> Result<Tx, sqlx::Error> {
    let mut tx = retry::begin(pool).await?;
    sqlx::query("SELECT set_config('app.user_id', $1, true)")
        .bind(user_id.to_string())
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

pub async fn public_tx(pool: &PgPool) -> Result<Tx, sqlx::Error> {
    let mut tx = retry::begin(pool).await?;
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

pub fn error_code(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .map(|code| code.into_owned())
}

pub fn constraint(error: &sqlx::Error) -> Option<&str> {
    error
        .as_database_error()
        .and_then(|database| database.constraint())
}

pub fn log_pool_stats(pool: &PgPool) {
    let total = pool.size();
    let idle = u32::try_from(pool.num_idle()).unwrap_or(total).min(total);
    tracing::info!(
        acquired_conns = total - idle,
        idle_conns = idle,
        total_conns = total,
        max_conns = pool.options().get_max_connections(),
        "Database pool stats"
    );
}
