use std::process::ExitCode;
use std::sync::Arc;

use betterguests::listings::{
    BackfillReport, CardBackfillService, PostgresListingStore, StoredPhotoObjects,
};
use betterguests::{db, logging, object_store};
use tokio_util::sync::CancellationToken;

const USAGE: &str = "Usage of backfill-photos:\n  -apply\n    \twrite card photos to storage and update photo records";

fn apply_flag(arguments: impl Iterator<Item = String>) -> Result<bool, String> {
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
        if name != "apply" {
            return Err(format!("flag provided but not defined: -{name}"));
        }
        apply = match value {
            None | Some("1" | "t" | "T" | "true" | "TRUE" | "True") => true,
            Some("0" | "f" | "F" | "false" | "FALSE" | "False") => false,
            Some(other) => return Err(format!("invalid boolean value {other:?} for -apply")),
        };
    }
    Ok(apply)
}

#[tokio::main]
async fn main() -> ExitCode {
    let apply = match apply_flag(std::env::args().skip(1)) {
        Ok(apply) => apply,
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    logging::configure(None);
    match run(apply).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("backfill failed: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(apply: bool) -> Result<(), String> {
    let stop = CancellationToken::new();
    let interrupted = stop.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            interrupted.cancel();
        }
    });

    let config = db::Config::from_env().map_err(|error| format!("database config: {error}"))?;
    let pool = db::open(&config)
        .await
        .map_err(|error| format!("database connection: {error}"))?;
    let objects = object_store::S3Store::from_env()
        .map_err(|error| format!("photo storage config: {error}"))?
        .ok_or_else(|| "photo storage is not configured".to_owned())?;

    let service = CardBackfillService::new(
        Arc::new(PostgresListingStore::new(pool.clone())),
        Arc::new(StoredPhotoObjects::new(Arc::new(objects))),
    );
    let (mode, (report, outcome)) = if apply {
        ("APPLIED", service.apply(&stop).await)
    } else {
        ("PREVIEW, nothing was written", service.preview(&stop).await)
    };
    print_report(mode, &report);
    pool.close().await;
    outcome.map_err(|error| error.to_string())
}

fn print_report(mode: &str, report: &BackfillReport) {
    println!("{mode}");
    println!("published photos: {}", report.photos);
    println!("already have a card: {}", report.already_sized);
    println!("keep the original: {}", report.kept_original);
    println!("can be resized: {}", report.resizable);
    println!("resized: {}", report.resized);
    println!("failed: {}", report.failed);
    println!(
        "full photos: {} KB, card versions: {} KB",
        report.original_bytes / 1024,
        report.card_bytes / 1024
    );
    for change in &report.changes {
        println!(
            "changed {} from {} to {}",
            change.photo_id, change.from, change.to
        );
    }
}
