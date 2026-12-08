use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use uuid::Uuid;

use super::super::service::{EXCERPT_CHARACTERS, excerpt_of};
use super::super::*;
use super::UTILITY_BILL;
use crate::auth::BoxError;

#[derive(Default)]
struct StoreStub {
    due: Vec<Due>,
    recorded: Mutex<Vec<ScanResult>>,
    failed: Mutex<Vec<Uuid>>,
}

#[async_trait]
impl Store for StoreStub {
    async fn due_for_scan(&self, _: i32) -> Result<Vec<Due>, Error> {
        Ok(self.due.clone())
    }

    async fn record(&self, result: &ScanResult) -> Result<bool, Error> {
        self.recorded.lock().unwrap().push(result.clone());
        Ok(false)
    }

    async fn record_failure(&self, proof_id: Uuid) -> Result<(), Error> {
        self.failed.lock().unwrap().push(proof_id);
        Ok(())
    }

    async fn forget_deleted_text(&self) -> Result<i32, Error> {
        Ok(0)
    }
}

struct ReaderStub(HashMap<String, String>);

#[async_trait]
impl DocumentReader for ReaderStub {
    async fn read(&self, key: &str, _: u64) -> Result<Vec<u8>, BoxError> {
        let data = self.0.get(key).ok_or("not found")?;
        Ok(data.clone().into_bytes())
    }
}

struct ExtractorStub {
    unsupported: bool,
}

#[async_trait]
impl TextExtractor for ExtractorStub {
    async fn extract(&self, data: &[u8], _: &str) -> Result<String, Error> {
        if self.unsupported {
            return Err(Error::UnsupportedType);
        }
        Ok(String::from_utf8_lossy(data).into_owned())
    }
}

fn scanned_at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 26, 12, 0, 0).unwrap()
}

fn phoenix_proof(owner_name: &str) -> Due {
    Due {
        proof_id: Uuid::new_v4(),
        object_key: "property-proofs/a/bill.pdf".to_owned(),
        content_type: "application/pdf".to_owned(),
        owner_name: owner_name.to_owned(),
        id_name: "Jason Coawette".to_owned(),
        address: Address {
            line1: "4122 East Cathedral Rock Drive".to_owned(),
            city: "Phoenix".to_owned(),
            postal_code: "85044".to_owned(),
        },
    }
}

async fn scan(proof: Due, file: Option<&str>, unsupported: bool) -> (i32, Vec<ScanResult>) {
    let files = file
        .map(|data| (proof.object_key.clone(), data.to_owned()))
        .into_iter()
        .collect();
    let store = Arc::new(StoreStub {
        due: vec![proof],
        ..StoreStub::default()
    });
    let scanned = Service::new(
        store.clone(),
        Arc::new(ReaderStub(files)),
        Arc::new(ExtractorStub { unsupported }),
    )
    .with_clock(scanned_at)
    .run_once()
    .await
    .unwrap();
    let recorded = store.recorded.lock().unwrap().clone();
    (scanned, recorded)
}

#[tokio::test]
async fn run_once_records_the_name_and_address_found_in_the_document() {
    let (scanned, recorded) = scan(phoenix_proof(""), Some(UTILITY_BILL), false).await;

    assert_eq!(scanned, 1);
    let got = &recorded[0];
    assert_eq!(got.found_name, "JASON M. COAWETTE");
    assert_eq!(got.name_verdict, NameVerdict::Match);
    assert!(got.address_matched);
    assert_eq!(got.scanned_at, scanned_at());
    assert_eq!(got.error, "");
    assert!(got.excerpt.starts_with("Juniper Valley"));
}

#[tokio::test]
async fn the_owner_name_is_expected_when_the_host_lists_with_permission() {
    let (_, recorded) = scan(phoenix_proof("Maria Lopez"), Some(UTILITY_BILL), false).await;

    assert_eq!(recorded[0].name_verdict, NameVerdict::NotFound);
}

#[tokio::test]
async fn an_unreadable_file_is_recorded_with_its_error() {
    let (_, recorded) = scan(phoenix_proof(""), Some("x"), true).await;

    assert_eq!(recorded[0].error, "this file type cannot be read");
    assert_eq!(recorded[0].name_verdict, NameVerdict::NotFound);
    assert_eq!(recorded[0].excerpt, "");
}

#[tokio::test]
async fn a_document_that_cannot_be_downloaded_is_retried_later() {
    let (scanned, recorded) = scan(phoenix_proof(""), None, false).await;

    assert_eq!(scanned, 0);
    assert!(recorded.is_empty());
}

#[test]
fn the_excerpt_is_short_and_on_one_line() {
    let got = excerpt_of(&"word\n".repeat(400));

    assert_eq!(got.chars().count(), EXCERPT_CHARACTERS);
    assert!(!got.contains('\n'));
}

#[test]
fn the_job_is_off_unless_the_flag_is_true() {
    for (value, want) in [
        ("", false),
        ("false", false),
        ("1", false),
        ("true", true),
        (" TRUE ", true),
    ] {
        assert_eq!(enabled(|_| value.to_owned()), want, "{value:?}");
    }
}

#[tokio::test]
async fn run_once_records_the_newest_date_on_the_bill() {
    let bill = format!("{UTILITY_BILL}\nStatement date: Nov 3, 2026\nTotal due Dec 4, 2026");

    let (_, recorded) = scan(phoenix_proof(""), Some(&bill), false).await;

    assert_eq!(
        recorded[0].document_date,
        NaiveDate::from_ymd_opt(2026, 11, 3)
    );
}

#[tokio::test]
async fn a_failed_download_is_remembered() {
    let proof = phoenix_proof("");
    let proof_id = proof.proof_id;
    let store = Arc::new(StoreStub {
        due: vec![proof],
        ..StoreStub::default()
    });

    Service::new(
        store.clone(),
        Arc::new(ReaderStub(HashMap::new())),
        Arc::new(ExtractorStub { unsupported: false }),
    )
    .run_once()
    .await
    .unwrap();

    assert_eq!(*store.failed.lock().unwrap(), [proof_id]);
}
