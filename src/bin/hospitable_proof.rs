#[path = "hospitable_proof/report.rs"]
mod report;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail, ensure};
use betterguests::db;
use betterguests::third_party_integrations::pms::{
    HospitableSource, HostTokens, PersonalTokens, PostgresConnectionStore, PropertyLinks,
    ProviderName, SignInService, apps_from_lookup,
};
use chrono::NaiveDate;
use tokio::time::Instant;
use uuid::Uuid;

const USAGE: &str = "Usage: hospitable_proof <listing id> <arrival, YYYY-MM-DD> <confirmation code>
Reads one booking from the host's own Hospitable account. It changes nothing.";
const TIME_LIMIT: Duration = Duration::from_secs(45);

struct Wanted {
    listing_id: Uuid,
    arrival: NaiveDate,
    code: String,
}

fn wanted(arguments: impl Iterator<Item = String>) -> anyhow::Result<Wanted> {
    let arguments: Vec<String> = arguments.collect();
    let [listing_id, arrival, code] = arguments.as_slice() else {
        bail!("{USAGE}");
    };
    ensure!(!code.trim().is_empty(), "{USAGE}");
    Ok(Wanted {
        listing_id: listing_id.parse().context("the listing id is not valid")?,
        arrival: arrival.parse().context("the arrival date is not valid")?,
        code: code.trim().to_owned(),
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    let outcome = async {
        let wanted = wanted(std::env::args().skip(1))?;
        tokio::time::timeout(TIME_LIMIT, prove(&wanted))
            .await
            .map_err(|_| anyhow!("it took too long"))?
    };
    match outcome.await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("STOPPED: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn saved_token(
    store: Arc<PostgresConnectionStore>,
    host_id: Uuid,
    deadline: Instant,
) -> anyhow::Result<(String, &'static str)> {
    let setting = |name: &str| std::env::var(name).unwrap_or_default();
    let provider = ProviderName::HOSPITABLE;
    let key = setting("PMS_TOKEN_KEY");
    if !key.trim().is_empty() {
        let personal = PersonalTokens::new(&key, store.clone())?;
        if personal.holds(host_id, &provider).await? {
            let token = personal.access_token(host_id, &provider, deadline).await?;
            return Ok((token, "the host's personal access token"));
        }
    }
    let apps = apps_from_lookup(setting)?;
    let token = SignInService::new(&apps)
        .with_vault(store)
        .kept_access_token(host_id, &provider, deadline)
        .await
        .context("the host's saved Hospitable sign in could not be used")?
        .context(
            "the saved sign in is more than 12 hours old, and renewing it would change it. \
             Open the listing, ask for a price so the site renews it, then run this again",
        )?;
    Ok((token, "the host's Hospitable sign in through our app"))
}

async fn prove(wanted: &Wanted) -> anyhow::Result<()> {
    let config = db::Config::from_env()?;
    let pool = db::open_read_only(&config).await?;
    let store = Arc::new(PostgresConnectionStore::new(pool.clone()));
    let deadline = Instant::now() + TIME_LIMIT;
    let linked = store
        .property_for(wanted.listing_id)
        .await?
        .context("this listing is not linked to a property system")?;
    ensure!(
        linked.provider == ProviderName::HOSPITABLE,
        "this listing is linked to {}, not Hospitable",
        linked.provider
    );
    let (token, connection) = saved_token(store, linked.host_id, deadline).await?;
    pool.close().await;
    println!("READ ONLY: nothing is changed here or in Hospitable");
    println!("Connection: {connection}");
    let (status, reply) = HospitableSource::new("", "")
        .raw_reservations(
            &token,
            &linked.property_id,
            wanted.arrival,
            &wanted.code,
            deadline,
        )
        .await?;
    println!("Hospitable answered: {status}");
    match status {
        200 => {}
        401 => bail!("Hospitable refused the saved connection"),
        403 => bail!("no permission to read bookings: the app most likely lacks reservation:read"),
        _ => bail!("Hospitable did not give a usable answer"),
    }
    let reservation = report::found(&reply, &wanted.code)
        .context("no booking with that code and arrival date on this property")?;
    for line in report::report(reservation) {
        println!("{line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(arguments: &[&str]) -> anyhow::Result<Wanted> {
        wanted(arguments.iter().map(|argument| (*argument).to_owned()))
    }

    #[test]
    fn it_needs_a_listing_a_date_and_a_code() {
        let listing = "dfb7d4c5-cb68-4e1b-883e-5a9f26459954";
        assert!(parsed(&[listing, "2027-01-10", "HOST-TEST01"]).is_ok());
        assert!(parsed(&[listing, "2027-01-10"]).is_err());
        assert!(parsed(&[listing, "2027-01-10", " "]).is_err());
        assert!(parsed(&[listing, "Jan 10", "HOST-TEST01"]).is_err());
        assert!(parsed(&["listing", "2027-01-10", "HOST-TEST01"]).is_err());
    }
}
