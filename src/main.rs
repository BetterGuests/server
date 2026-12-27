use std::process::ExitCode;
use std::time::Duration;

use anyhow::anyhow;
use betterguests::server::{self, RouteJobs, supervise};
use betterguests::{db, deployment, logging, monitoring};
use tokio::task::JoinSet;
use tokio::time::{Instant, interval_at, timeout};

const DATABASE_STARTUP_WAIT: Duration = Duration::from_secs(60);
const POOL_STATS_EVERY: Duration = Duration::from_secs(5 * 60);
const POOL_CLOSE_WAIT: Duration = Duration::from_secs(5);

macro_rules! supervised {
    ($jobs:ident, $name:literal, $service:expr) => {{
        let service = std::sync::Arc::clone(&$service);
        $jobs.spawn(supervise($name, move || {
            let service = std::sync::Arc::clone(&service);
            async move { service.run().await }
        }));
    }};
}

#[tokio::main]
async fn main() -> ExitCode {
    let (sentry, guard, monitoring_failure) =
        match monitoring::install(monitoring::Config::from_env()) {
            Ok((layer, guard)) => (layer, Some(guard), None),
            Err(error) => (None, None, Some(error)),
        };
    logging::configure(sentry);
    server::record_panic_stacks();
    if let Some(error) = monitoring_failure {
        tracing::warn!(error = format!("{error:#}"), "Error monitoring is disabled");
    }
    let outcome = run().await;
    if let Err(error) = &outcome {
        tracing::error!(error = format!("{error:#}"), "Server failed");
    }
    if let Some(guard) = guard {
        guard.flush();
    }
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

async fn run() -> anyhow::Result<()> {
    let setting = |name: &str| std::env::var(name).unwrap_or_default();
    let config =
        db::Config::from_lookup(setting).map_err(|error| anyhow!("database config: {error:#}"))?;
    let pool = timeout(
        DATABASE_STARTUP_WAIT,
        db::open_with_retry(&config, DATABASE_STARTUP_WAIT),
    )
    .await
    .map_err(|_| anyhow!("database connection: context deadline exceeded"))?
    .map_err(|error| anyhow!("database connection: {error}"))?;

    let mut jobs = JoinSet::new();
    let watched = pool.clone();
    jobs.spawn(async move {
        let mut every = interval_at(Instant::now() + POOL_STATS_EVERY, POOL_STATS_EVERY);
        loop {
            every.tick().await;
            db::log_pool_stats(&watched);
        }
    });

    let (deps, route_jobs) = server::route_deps(&pool, &setting)?;
    let redaction = std::sync::Arc::new(server::redaction(&pool)?);
    let documents = std::sync::Arc::new(server::document_retention(&pool, &setting)?);
    let pauses = std::sync::Arc::new(server::verification_pauses(&pool));
    let photo_models = route_jobs.photo_models.clone();
    supervised!(jobs, "photo models", photo_models);
    if deployment::background_jobs(setting)? {
        let RouteJobs {
            host_billing,
            host_payouts,
            guest_payments,
            stay_payouts,
            boosts,
            trip_updates,
            calendar_sync,
            repull_sync,
            repull_sends,
            site_bookings,
            site_messages,
            account_deletion,
            listing_purge,
            photo_models: _,
        } = route_jobs;
        supervised!(jobs, "id redaction", redaction);
        supervised!(jobs, "document retention", documents);
        if let Some(scan) = server::document_scan(&pool, &setting) {
            let scan = std::sync::Arc::new(scan);
            supervised!(jobs, "document scan", scan);
        }
        supervised!(jobs, "verification pauses", pauses);
        supervised!(jobs, "host fee retries", host_billing);
        supervised!(jobs, "host payment sign-up rechecks", host_payouts);
        supervised!(jobs, "open guest payments", guest_payments);
        supervised!(jobs, "host payouts", stay_payouts);
        supervised!(jobs, "boost renewals", boosts);
        supervised!(jobs, "trip updates", trip_updates);
        supervised!(jobs, "calendar sync", calendar_sync);
        if let Some(repull_sync) = repull_sync {
            supervised!(jobs, "Repull sync", repull_sync);
        }
        if let Some(repull_sends) = repull_sends {
            supervised!(jobs, "Repull sends", repull_sends);
        }
        supervised!(jobs, "bookings on host sites", site_bookings);
        supervised!(jobs, "messages from host sites", site_messages);
        supervised!(jobs, "account deletion", account_deletion);
        supervised!(jobs, "removed listing cleanup", listing_purge);
    } else {
        tracing::warn!(
            "Background jobs are off outside a deployment; set BACKGROUND_JOBS_ENABLED=true to run them against this database"
        );
    }

    let served = server::run_server(server::routes(&deps)).await;
    jobs.shutdown().await;
    let _ = timeout(POOL_CLOSE_WAIT, pool.close()).await;
    served
}
