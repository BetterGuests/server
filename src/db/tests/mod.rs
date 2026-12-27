mod accounts_sign_up;
mod copy_consistency;
mod foreign_keys;
mod read_only;
mod restore;
mod security;
mod tracing;

use std::time::Duration;

use sqlx::PgPool;

use super::{Config, open};

fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

async fn open_as(url: String, role: &str, max_connections: u32) -> PgPool {
    open(&Config {
        url,
        expected_role: role.to_owned(),
        application_name: "betterguests-security-test".to_owned(),
        max_connections,
        min_idle_connections: 0,
        connect_timeout: Duration::from_secs(5),
        max_connection_lifetime: Duration::from_secs(10 * 60),
        max_connection_idle_time: Duration::from_secs(60),
        reset_on_release: true,
    })
    .await
    .unwrap_or_else(|error| panic!("open {role} test pool: {error}"))
}
