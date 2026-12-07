use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use betterguests::time_zones::{
    BackfillReport, Move, PostgresTimeZoneStore, TimeZoneBackfillService, TimeZoneService,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

const RUN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const USAGE: &str = "Usage of backfill-time-zones:\n  -apply\n    \twrite the new time zones instead of only listing them";

#[derive(Debug, PartialEq, Eq)]
enum Arguments {
    Run { apply: bool },
    Help,
}

fn parse_arguments(arguments: impl Iterator<Item = String>) -> Result<Arguments, String> {
    let mut apply = false;
    for argument in arguments {
        if argument == "--" || !argument.starts_with('-') || argument == "-" {
            break;
        }
        let flag = argument
            .strip_prefix("--")
            .unwrap_or_else(|| &argument[1..]);
        let (name, value) = match flag.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (flag, None),
        };
        if name == "h" || name == "help" {
            return Ok(Arguments::Help);
        }
        if name != "apply" {
            return Err(format!("flag provided but not defined: -{name}"));
        }
        apply = match value {
            None | Some("1" | "t" | "T" | "true" | "TRUE" | "True") => true,
            Some("0" | "f" | "F" | "false" | "FALSE" | "False") => false,
            Some(other) => return Err(format!("invalid boolean value {other:?} for -apply")),
        };
    }
    Ok(Arguments::Run { apply })
}

#[tokio::main]
async fn main() -> ExitCode {
    let apply = match parse_arguments(std::env::args().skip(1)) {
        Ok(Arguments::Run { apply }) => apply,
        Ok(Arguments::Help) => {
            eprintln!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(apply).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("backfill failed: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(apply: bool) -> Result<(), String> {
    let database_url = std::env::var("TIME_ZONE_DATABASE_URL").unwrap_or_default();
    if database_url.is_empty() {
        return Err("TIME_ZONE_DATABASE_URL is required".to_owned());
    }
    let locator = TimeZoneService::new();
    let options: PgConnectOptions = database_url
        .parse()
        .map_err(|_| "TIME_ZONE_DATABASE_URL is invalid".to_owned())?;
    let pool = PgPoolOptions::new().connect_lazy_with(options);

    let service = TimeZoneBackfillService::new(
        Arc::new(locator),
        Arc::new(PostgresTimeZoneStore::new(pool.clone())),
    );
    let backfill = async {
        if apply {
            ("APPLIED", service.apply().await)
        } else {
            ("PREVIEW, nothing was written", service.preview().await)
        }
    };
    let (mode, outcome) = tokio::time::timeout(RUN_TIMEOUT, backfill)
        .await
        .map_err(|_| "context deadline exceeded".to_owned())?;
    let report = outcome.map_err(|error| error.to_string())?;
    print!("{}", render_report(mode, &report));
    pool.close().await;
    Ok(())
}

fn render_report(mode: &str, report: &BackfillReport) -> String {
    let mut lines = vec![
        mode.to_owned(),
        format!("listings on the default zone: {}", report.checked),
    ];
    push_moves(
        &mut lines,
        "no arrival guide, moved by -apply:",
        &report.ready,
    );
    push_moves(
        &mut lines,
        "arrival guide saved, ask the host:",
        &report.host_must_check,
    );
    lines.push(format!(
        "outside the supported zones: {}",
        report.unsupported.len()
    ));
    for listing in &report.unsupported {
        lines.push(format!(
            "  {}  {} {}",
            listing.id, listing.city, listing.region
        ));
    }
    lines.push(format!("changed: {}", report.changed.len()));
    lines.join("\n") + "\n"
}

fn push_moves(lines: &mut Vec<String>, heading: &str, moves: &[Move]) {
    lines.push(format!("{heading} {}", moves.len()));
    for Move { listing, zone } in moves {
        lines.push(format!(
            "  {}  {} {} -> {zone}  open bookings: {}",
            listing.id, listing.city, listing.region, listing.open_bookings
        ));
    }
}
