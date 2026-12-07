use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use uuid::Uuid;

use super::policy::days_between;
use super::{
    AGREEMENT_VERSION, DEFAULT_THRESHOLDS, Decision, Error, Facts, Hasher, Level, PhoneSource,
    Status, Step, Store, Thresholds, VerificationChecker, evaluate,
};
use crate::{bookings, stays};

const MAX_REASON_BYTES: usize = 300;

pub struct Service {
    store: Arc<dyn Store>,
    phones: Arc<dyn PhoneSource>,
    verified: Option<Arc<dyn VerificationChecker>>,
    hasher: Hasher,
    limits: Thresholds,
}

impl Service {
    pub fn new(
        store: Arc<dyn Store>,
        phones: Arc<dyn PhoneSource>,
        verified: Option<Arc<dyn VerificationChecker>>,
        hasher: Hasher,
    ) -> Self {
        Self {
            store,
            phones,
            verified,
            hasher,
            limits: DEFAULT_THRESHOLDS,
        }
    }

    pub async fn status(&self, account_id: Uuid) -> Result<Status, Error> {
        let facts = self.store.account(account_id).await?;
        let id_verified = self.current_verification(account_id).await?.is_some();
        Ok(Status {
            phone_verified: facts.phone_verified,
            agreement_accepted: facts.agreement_version == AGREEMENT_VERSION,
            current_agreement_version: AGREEMENT_VERSION.to_owned(),
            id_verified,
            completed_stays: facts.completed_stays,
            team_requires_id: facts.team_requires_id,
        })
    }

    async fn current_verification(&self, account_id: Uuid) -> Result<Option<Uuid>, Error> {
        let Some(verified) = &self.verified else {
            return Ok(None);
        };
        verified
            .current_verification_id(account_id)
            .await
            .map_err(|error| Error::Check("check ID verification", error))
    }

    pub async fn sync_phone(&self, account_id: Uuid) -> Result<Status, Error> {
        let number = self
            .phones
            .verified_phone(account_id)
            .await
            .map_err(|error| Error::Check("read verified phone", error))?;
        let hash = (!number.is_empty())
            .then(|| self.hasher.phone(&number).ok())
            .flatten();
        let Some(hash) = hash else {
            self.store.remove_phone(account_id).await?;
            return Err(Error::NoVerifiedPhone);
        };
        self.store
            .add_identifier(account_id, "phone", &hash)
            .await?;
        self.status(account_id).await
    }

    pub async fn accept_agreement(&self, account_id: Uuid, version: &str) -> Result<Status, Error> {
        if version != AGREEMENT_VERSION {
            return Err(Error::AgreementOutdated);
        }
        self.store.accept_agreement(account_id, version).await?;
        self.status(account_id).await
    }

    pub async fn record_card(&self, account_id: Uuid, fingerprint: &str) {
        let Ok(hash) = self.hasher.card(fingerprint) else {
            return;
        };
        if let Err(error) = self.store.add_identifier(account_id, "card", &hash).await {
            tracing::warn!(%error, "Could not record a card for ban matching");
        }
    }

    pub async fn requirements(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<Decision, Error> {
        self.decide(guest_id, listing_id, starts_on, ends_on)
            .await
            .map(|(decision, _)| decision)
    }

    async fn decide(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<(Decision, Option<Uuid>), Error> {
        if ends_on <= starts_on {
            return Err(Error::BadDates);
        }
        let account = self.store.account(guest_id).await?;
        let listing = self.store.listing(guest_id, listing_id).await?;
        let verification = self.current_verification(guest_id).await?;
        let stay_cents = self
            .store
            .stay_cents(guest_id, listing_id, starts_on, ends_on)
            .await?;
        let facts = Facts {
            phone_verified: account.phone_verified,
            agreement_current: account.agreement_version == AGREEMENT_VERSION,
            id_verified: verification.is_some(),
            completed_stays: account.completed_stays,
            team_requires_id: account.team_requires_id,
            shared_identifier: account.shared_identifier,
            linked_to_ban: account.linked_to_ban,
            host_requires_id: listing.requires_id,
            nights: days_between(starts_on, ends_on),
            total_cents: stay_cents,
            days_until_start: days_between(today(Utc::now(), &listing.time_zone), starts_on),
        };
        Ok((evaluate(facts, self.limits), verification))
    }

    pub async fn set_listing_requirement(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        required: bool,
    ) -> Result<(), Error> {
        self.store
            .set_listing_requirement(host_id, listing_id, required)
            .await
    }

    pub async fn listing_requirement(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<bool, Error> {
        self.store.listing_requirement(host_id, listing_id).await
    }

    pub async fn set_team_requirement(
        &self,
        admin_id: Uuid,
        account_id: Uuid,
        required: bool,
        reason: &str,
    ) -> Result<(), Error> {
        require_reason(required, reason)?;
        self.store
            .set_team_requirement(admin_id, account_id, required, reason)
            .await
    }

    pub async fn set_link_clearance(
        &self,
        admin_id: Uuid,
        account_id: Uuid,
        cleared: bool,
        reason: &str,
    ) -> Result<(), Error> {
        require_reason(cleared, reason)?;
        self.store
            .set_link_clearance(admin_id, account_id, cleared, reason)
            .await
    }
}

fn require_reason(needed: bool, reason: &str) -> Result<(), Error> {
    if needed && (reason.is_empty() || reason.len() > MAX_REASON_BYTES) {
        return Err(Error::ReasonRequired);
    }
    Ok(())
}

pub(super) fn today(now: DateTime<Utc>, zone: &str) -> NaiveDate {
    stays::date_in(now, zone).unwrap_or_else(|_| now.date_naive())
}

#[async_trait]
impl bookings::GuestGate for Service {
    async fn admit(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<bookings::Admission, bookings::Error> {
        let (decision, verification) = self
            .decide(guest_id, listing_id, starts_on, ends_on)
            .await
            .map_err(|error| match error {
                Error::ListingNotFound => bookings::Error::InvalidBooking(String::new()),
                other => bookings::Error::Other(other.into()),
            })?;
        if decision.blocked {
            return Err(bookings::Error::BookingRefused);
        }
        if !decision.missing.is_empty() {
            return Err(steps_required(&decision.missing));
        }
        if decision.level == Level::IdCheck && verification.is_none() {
            return Err(steps_required(&[Step::IdCheck]));
        }
        Ok(bookings::Admission {
            level: decision.level.as_str().to_owned(),
            verification_id: verification,
        })
    }
}

fn steps_required(missing: &[Step]) -> bookings::Error {
    bookings::Error::StepsRequired(
        missing
            .iter()
            .map(|step| step.as_str().to_owned())
            .collect(),
    )
}

#[async_trait]
impl bookings::LinkChecker for Service {
    async fn linked_to_ban(&self, account_id: Uuid) -> anyhow::Result<bool> {
        Ok(self.store.account(account_id).await?.linked_to_ban)
    }
}
