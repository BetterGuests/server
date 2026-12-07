use std::sync::Arc;

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use uuid::Uuid;

use super::{CONSENT_BIOMETRIC, Consent, Error, MINIMUM_AGE, Status, Store};

const EARLIEST_BIRTH_YEAR: i32 = 1900;
const MAX_POLICY_VERSION_BYTES: usize = 40;

pub struct ComplianceService {
    store: Arc<dyn Store>,
    now: fn() -> DateTime<Utc>,
}

impl ComplianceService {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self::with_clock(store, Utc::now)
    }

    pub fn with_clock(store: Arc<dyn Store>, now: fn() -> DateTime<Utc>) -> Self {
        Self { store, now }
    }

    pub async fn confirm_age(&self, account_id: Uuid, date_of_birth: &str) -> Result<(), Error> {
        let birth = parse_date(date_of_birth).ok_or(Error::InvalidDateOfBirth)?;
        let today = (self.now)().date_naive();
        if birth.year() < EARLIEST_BIRTH_YEAR || birth > today {
            return Err(Error::InvalidDateOfBirth);
        }
        if age_on(birth, today) < MINIMUM_AGE {
            return Err(Error::Underage);
        }
        self.store.save_age(account_id, birth).await
    }

    pub async fn is_adult(&self, account_id: Uuid) -> Result<bool, Error> {
        self.store.has_age(account_id).await
    }

    pub async fn grant_consent(
        &self,
        account_id: Uuid,
        kind: &str,
        policy_version: &str,
    ) -> Result<(), Error> {
        let known = kind == CONSENT_BIOMETRIC;
        if !known || policy_version.is_empty() || policy_version.len() > MAX_POLICY_VERSION_BYTES {
            return Err(Error::InvalidConsent);
        }
        self.store
            .save_consent(&Consent {
                id: Uuid::new_v4(),
                account_id,
                kind: kind.to_owned(),
                policy_version: policy_version.to_owned(),
                granted_at: (self.now)(),
            })
            .await
    }

    pub async fn has_consent(&self, account_id: Uuid, kind: &str) -> Result<bool, Error> {
        self.store.has_consent(account_id, kind).await
    }

    pub async fn status(&self, account_id: Uuid) -> Result<Status, Error> {
        Ok(Status {
            adult_confirmed: self.is_adult(account_id).await?,
            biometric_consent: self.has_consent(account_id, CONSENT_BIOMETRIC).await?,
        })
    }
}

fn parse_date(value: &str) -> Option<NaiveDate> {
    if value.len() != "2006-01-02".len() {
        return None;
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()
}

fn age_on(birth: NaiveDate, today: NaiveDate) -> i32 {
    let birthday_passed = (today.month(), today.day()) >= (birth.month(), birth.day());
    today.year() - birth.year() - i32::from(!birthday_passed)
}
