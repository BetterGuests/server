use std::time::Duration;

const DEFAULT_MAX_CONNECTIONS: u32 = 5;
const ROLE_CONNECTION_LIMIT: u32 = 20;

#[derive(Clone, Debug)]
pub struct Config {
    pub url: String,
    pub expected_role: String,
    pub application_name: String,
    pub max_connections: u32,
    pub min_idle_connections: u32,
    pub connect_timeout: Duration,
    pub max_connection_lifetime: Duration,
    pub max_connection_idle_time: Duration,
    pub reset_on_release: bool,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|key| std::env::var(key).unwrap_or_default())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> String) -> anyhow::Result<Self> {
        let url = lookup("DATABASE_URL");
        anyhow::ensure!(!url.is_empty(), "DATABASE_URL is required");
        let max_connections = max_connections(&lookup("DB_MAX_CONNS"))?;
        let expected_role = lookup("DB_EXPECTED_ROLE");
        anyhow::ensure!(!expected_role.is_empty(), "DB_EXPECTED_ROLE is required");
        let mut application_name = lookup("DB_APPLICATION_NAME");
        if application_name.is_empty() {
            application_name = "api".to_owned();
        }
        Ok(Self {
            url,
            expected_role,
            application_name,
            max_connections,
            min_idle_connections: min_idle(&lookup("DB_MIN_IDLE_CONNS"), max_connections)?,
            connect_timeout: Duration::from_secs(5),
            max_connection_lifetime: Duration::from_secs(30 * 60),
            max_connection_idle_time: Duration::from_secs(5 * 60),
            reset_on_release: reset_on_release(&lookup("DB_RESET_ON_RELEASE"))?,
        })
    }
}

fn max_connections(value: &str) -> anyhow::Result<u32> {
    if value.is_empty() {
        return Ok(DEFAULT_MAX_CONNECTIONS);
    }
    match value.parse() {
        Ok(parsed) if (1..=ROLE_CONNECTION_LIMIT).contains(&parsed) => Ok(parsed),
        _ => anyhow::bail!("DB_MAX_CONNS must be between 1 and {ROLE_CONNECTION_LIMIT}"),
    }
}

fn min_idle(value: &str, max: u32) -> anyhow::Result<u32> {
    if value.is_empty() {
        return Ok(1);
    }
    match value.parse() {
        Ok(parsed) if parsed <= max => Ok(parsed),
        _ => anyhow::bail!("DB_MIN_IDLE_CONNS must be between 0 and DB_MAX_CONNS ({max})"),
    }
}

fn reset_on_release(value: &str) -> anyhow::Result<bool> {
    match value {
        "" | "1" | "t" | "T" | "true" | "TRUE" | "True" => Ok(true),
        "0" | "f" | "F" | "false" | "FALSE" | "False" => Ok(false),
        _ => anyhow::bail!("DB_RESET_ON_RELEASE must be true or false"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup<'a>(pairs: &'a [(&str, &str)]) -> impl Fn(&str) -> String + 'a {
        |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.to_string())
                .unwrap_or_default()
        }
    }

    #[test]
    fn defaults_apply_when_only_the_required_settings_are_present() {
        let config = Config::from_lookup(lookup(&[
            ("DATABASE_URL", "postgres://localhost/db"),
            ("DB_EXPECTED_ROLE", "app"),
        ]))
        .unwrap();
        assert_eq!(config.max_connections, 5);
        assert_eq!(config.min_idle_connections, 1);
        assert_eq!(config.application_name, "api");
        assert!(config.reset_on_release);
    }

    #[test]
    fn missing_or_out_of_range_settings_are_refused() {
        assert!(Config::from_lookup(lookup(&[])).is_err());
        assert!(Config::from_lookup(lookup(&[("DATABASE_URL", "postgres://x")])).is_err());
        assert!(max_connections("21").is_err());
        assert!(min_idle("6", 5).is_err());
        assert!(reset_on_release("maybe").is_err());
    }

    fn config_with(extra: &[(&str, &str)]) -> anyhow::Result<Config> {
        let mut pairs = vec![
            ("DATABASE_URL", "postgres://example.invalid/database"),
            ("DB_EXPECTED_ROLE", "betterguests_app"),
        ];
        pairs.extend_from_slice(extra);
        Config::from_lookup(lookup(&pairs))
    }

    #[test]
    fn a_pool_larger_than_the_role_limit_is_refused() {
        assert!(config_with(&[("DB_MAX_CONNS", "21")]).is_err());
    }

    #[test]
    fn idle_connections_are_read_between_zero_and_the_maximum() {
        let full = config_with(&[("DB_MAX_CONNS", "5"), ("DB_MIN_IDLE_CONNS", "5")]).unwrap();
        assert_eq!(full.min_idle_connections, 5);
        let none = config_with(&[("DB_MIN_IDLE_CONNS", "0")]).unwrap();
        assert_eq!(none.min_idle_connections, 0);
        for value in ["-1", "abc", "6", "2.5"] {
            let result = config_with(&[("DB_MAX_CONNS", "5"), ("DB_MIN_IDLE_CONNS", value)]);
            assert!(result.is_err(), "{value}");
        }
    }

    #[test]
    fn the_reset_on_release_can_be_turned_off() {
        for value in ["false", "0"] {
            let config = config_with(&[("DB_RESET_ON_RELEASE", value)]).unwrap();
            assert!(!config.reset_on_release, "{value}");
        }
        assert!(config_with(&[("DB_RESET_ON_RELEASE", "maybe")]).is_err());
    }
}
