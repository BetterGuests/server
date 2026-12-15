use std::sync::Arc;

use chrono::{DateTime, Utc};

use super::super::*;
use super::{day, instant};

fn fixed_now() -> DateTime<Utc> {
    instant(2026, 11, 29, 0)
}

fn accepted(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/identity/testdata")
        .join(name);
    let raw = std::fs::read(path).expect(name);
    accept(&raw).expect(name).jpeg
}

#[tokio::test]
async fn real_readers_on_synthetic_documents() {
    if std::env::var("IDENTITY_REAL_TOOLS").as_deref() != Ok("1") {
        return;
    }
    let reader = DocumentReader::with_tool(Arc::new(CommandTool), fixed_now);

    let facts = reader
        .read_license(&accepted("license_back.jpg"))
        .await
        .expect("license barcode");
    assert!(facts.read);
    assert_eq!(facts.jurisdiction, "IL");
    assert_eq!(facts.country, "USA");
    assert_eq!(facts.expires_on, Some(day(2031, 4, 9)));
    assert_eq!(facts.birth_date, Some(day(1990, 4, 9)));
    let outcome = assess(
        DocumentType::DriversLicense,
        &[],
        &facts,
        &PassportFacts::default(),
        fixed_now(),
    );
    assert_eq!(outcome.assurance, Assurance::FormatValidated, "{outcome:?}");
    assert!(outcome.reasons.is_empty());
    assert_eq!(outcome.issuing_region, "");
    assert_eq!(outcome.document_expires, None);

    assert!(
        matches!(
            reader.read_license(&accepted("passport_page.jpg")).await,
            Err(Error::Unreadable)
        ),
        "a photo with no barcode is unreadable, not an error"
    );

    let facts = reader
        .read_passport(&accepted("passport_page.jpg"))
        .await
        .expect("passport MRZ");
    assert!(facts.read && facts.mrz.checks_pass(), "{facts:?}");
    assert_eq!(facts.mrz.issuing_state, "UTO");
    assert_eq!(facts.mrz.expires_on, Some(day(2031, 4, 9)));
    let outcome = assess(
        DocumentType::Passport,
        &[],
        &LicenseFacts::default(),
        &facts,
        fixed_now(),
    );
    assert_eq!(outcome.assurance, Assurance::FormatValidated, "{outcome:?}");
    assert_eq!(outcome.issuing_country, "UTO");
}
