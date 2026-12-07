const UNREADABLE_TARGET: &str = "refusing migrations: MIGRATION_DATABASE_URL must be a postgres:// URL naming a host and database";

fn hosted(lookup: &impl Fn(&str) -> String) -> bool {
    !lookup("RAILWAY_DEPLOYMENT_ID").is_empty()
}

pub fn background_jobs(lookup: impl Fn(&str) -> String) -> anyhow::Result<bool> {
    let value = lookup("BACKGROUND_JOBS_ENABLED");
    match value.trim() {
        "" => Ok(hosted(&lookup)),
        "1" | "t" | "T" | "true" | "TRUE" | "True" => Ok(true),
        "0" | "f" | "F" | "false" | "FALSE" | "False" => Ok(false),
        _ => anyhow::bail!("BACKGROUND_JOBS_ENABLED must be true or false"),
    }
}

pub fn allow_migration(lookup: impl Fn(&str) -> String, database_url: &str) -> anyhow::Result<()> {
    if hosted(&lookup) {
        return Ok(());
    }
    let parsed = url::Url::parse(database_url).map_err(|_| anyhow::anyhow!(UNREADABLE_TARGET))?;
    let Some(host) = parsed.host_str().filter(|host| !host.is_empty()) else {
        anyhow::bail!(UNREADABLE_TARGET);
    };
    anyhow::ensure!(
        !parsed.path().trim_matches('/').is_empty(),
        UNREADABLE_TARGET
    );
    let authority = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    let target = format!("{authority}{}", parsed.path());
    anyhow::ensure!(
        lookup("MIGRATE_TARGET") == target,
        "refusing migrations from this machine: to change {target} on purpose, set MIGRATE_TARGET={target} for this one command"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TUNNEL: &str = "postgres://migrator:secret@127.0.0.1:15432/railway?sslmode=disable";

    fn env<'a>(values: &'a [(&str, &str)]) -> impl Fn(&str) -> String + 'a {
        |name| {
            values
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
                .unwrap_or_default()
        }
    }

    #[test]
    fn background_jobs_run_only_in_a_deployment_or_when_asked() {
        let cases: [(&[(&str, &str)], bool); 6] = [
            (&[], false),
            (&[("RAILWAY_ENVIRONMENT_ID", "e")], false),
            (&[("RAILWAY_DEPLOYMENT_ID", "d")], true),
            (
                &[
                    ("RAILWAY_DEPLOYMENT_ID", "d"),
                    ("BACKGROUND_JOBS_ENABLED", "false"),
                ],
                false,
            ),
            (&[("BACKGROUND_JOBS_ENABLED", "true")], true),
            (&[("BACKGROUND_JOBS_ENABLED", " true ")], true),
        ];
        for (values, want) in cases {
            assert_eq!(background_jobs(env(values)).unwrap(), want, "{values:?}");
        }
        assert!(background_jobs(env(&[("BACKGROUND_JOBS_ENABLED", "yes please")])).is_err());
    }

    #[test]
    fn only_a_named_database_or_a_deployment_may_be_migrated() {
        assert!(allow_migration(env(&[]), TUNNEL).is_err());
        let other = [("MIGRATE_TARGET", "127.0.0.1:55432/betterguests_test")];
        assert!(allow_migration(env(&other), TUNNEL).is_err());
        let named = [("MIGRATE_TARGET", "127.0.0.1:15432/railway")];
        assert!(allow_migration(env(&named), TUNNEL).is_ok());
        assert!(allow_migration(env(&[("RAILWAY_DEPLOYMENT_ID", "d")]), TUNNEL).is_ok());
        assert!(allow_migration(env(&[("MIGRATE_TARGET", "/")]), "host=db dbname=x").is_err());
    }

    #[test]
    fn the_refusal_never_repeats_the_password() {
        let error = allow_migration(env(&[]), TUNNEL).unwrap_err().to_string();
        assert!(!error.contains("secret"));
        assert!(error.contains("127.0.0.1:15432/railway"));
    }
}
