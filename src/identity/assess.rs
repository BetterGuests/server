use chrono::{DateTime, Datelike, Days, NaiveDate, Utc};
use serde_json::{Map, Value};

use super::{ADULT_AGE, Assurance, DocumentType, FaceMatch, Mrz, NameParts, Quality, ReviewReason};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LicenseFacts {
    pub read: bool,
    pub expires_on: Option<NaiveDate>,
    pub birth_date: Option<NaiveDate>,
    pub jurisdiction: String,
    pub name: NameParts,
    pub country: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassportFacts {
    pub read: bool,
    pub mrz: Mrz,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub assurance: Assurance,
    pub reasons: Vec<ReviewReason>,
    pub signals: Map<String, Value>,
    pub issuing_country: String,
    pub issuing_region: String,
    pub document_expires: Option<NaiveDate>,
    pub face: Option<FaceMatch>,
}

impl Outcome {
    pub(super) fn received() -> Self {
        Self {
            assurance: Assurance::DocumentReceived,
            reasons: Vec::new(),
            signals: Map::new(),
            issuing_country: String::new(),
            issuing_region: String::new(),
            document_expires: None,
            face: None,
        }
    }

    fn signal(&mut self, name: &str, value: impl Into<Value>) {
        self.signals.insert(name.to_owned(), value.into());
    }

    fn flagged(&self, reason: ReviewReason) -> bool {
        self.reasons.contains(&reason)
    }

    fn still_valid(&self) -> bool {
        !self.flagged(ReviewReason::DocumentExpired) && !self.flagged(ReviewReason::UnderAge)
    }
}

pub fn assess(
    kind: DocumentType,
    qualities: &[Quality],
    license: &LicenseFacts,
    passport: &PassportFacts,
    now: DateTime<Utc>,
) -> Outcome {
    let mut outcome = Outcome::received();
    for quality in qualities {
        if !quality.problems.is_empty() {
            outcome.add_reason(ReviewReason::QualityLow);
            outcome.signal("quality_problems", quality.problems.clone());
        }
    }
    let today = now.date_naive();
    match kind {
        DocumentType::DriversLicense | DocumentType::StateId => {
            assess_license(&mut outcome, license, today)
        }
        DocumentType::Passport => assess_passport(&mut outcome, passport, today),
        DocumentType::Unknown => outcome.add_reason(ReviewReason::UnsupportedDocument),
    }
    outcome
}

fn assess_license(outcome: &mut Outcome, license: &LicenseFacts, today: NaiveDate) {
    outcome.signal("barcode_read", license.read);
    if !license.read {
        outcome.add_reason(ReviewReason::BarcodeUnreadable);
        return;
    }
    outcome.assurance = Assurance::DocumentReadable;
    if under_age(license.birth_date, today) {
        outcome.add_reason(ReviewReason::UnderAge);
    }
    let consistent = license.birth_date.is_some_and(|born| born < today)
        && license.expires_on > license.birth_date
        && !upper_letters(&license.jurisdiction, 2).is_empty()
        && !country_from_barcode(&license.country).is_empty();
    outcome.signal("fields_consistent", consistent);
    if !consistent {
        outcome.add_reason(ReviewReason::FieldsInconsistent);
    }
    if license.expires_on.is_some_and(|expires| expires < today) {
        outcome.add_reason(ReviewReason::DocumentExpired);
    }
    if consistent && outcome.still_valid() {
        outcome.assurance = Assurance::FormatValidated;
    }
}

fn assess_passport(outcome: &mut Outcome, passport: &PassportFacts, today: NaiveDate) {
    outcome.signal("mrz_read", passport.read);
    if !passport.read {
        outcome.add_reason(ReviewReason::MrzUnreadable);
        return;
    }
    outcome.assurance = Assurance::DocumentReadable;
    let mrz = &passport.mrz;
    if under_age(mrz.birth_date, today) {
        outcome.add_reason(ReviewReason::UnderAge);
    }
    outcome.issuing_country = upper_letters(&mrz.issuing_state, 3).to_owned();
    outcome.document_expires = mrz.expires_on.and_then(|day| day.with_day(1));
    outcome.signal("mrz_checks_pass", mrz.checks_pass());
    if !mrz.checks_pass() {
        outcome.add_reason(ReviewReason::MrzCheckFailed);
        outcome.signal("mrz_failed_fields", mrz.failed.clone());
    }
    if mrz.expires_on.is_some_and(|expires| expires < today) {
        outcome.add_reason(ReviewReason::DocumentExpired);
    }
    if mrz.checks_pass() && outcome.still_valid() {
        outcome.assurance = Assurance::FormatValidated;
    }
}

fn years_later(day: NaiveDate, years: i32) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(day.year() + years, day.month(), 1)?
        .checked_add_days(Days::new(u64::from(day.day()) - 1))
}

fn under_age(born: Option<NaiveDate>, today: NaiveDate) -> bool {
    born.is_some_and(|born| {
        born <= today && years_later(born, ADULT_AGE).is_some_and(|adult| adult > today)
    })
}

fn upper_letters(value: &str, length: usize) -> &str {
    if value.len() == length && value.bytes().all(|byte| byte.is_ascii_uppercase()) {
        value
    } else {
        ""
    }
}

pub(super) fn country_from_barcode(country: &str) -> &str {
    match country {
        "USA" | "CAN" => country,
        "" => "USA",
        _ => "",
    }
}
