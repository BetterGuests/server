use std::sync::Arc;

use uuid::Uuid;

use super::{Error, Facts, FactsStore, Tier, VerificationChecker};

const GOOD_MINIMUM_STAYS: i64 = 1;
const GREAT_MINIMUM_STAYS: i64 = 3;
const GREAT_MINIMUM_REVIEWS: i64 = 2;
const GREAT_MINIMUM_AVERAGE: f64 = 4.5;
const TOP_MINIMUM_STAYS: i64 = 8;
const TOP_MINIMUM_REVIEWS: i64 = 2;
const TOP_MINIMUM_AVERAGE: f64 = 4.8;
const LOWEST_ACCEPTABLE_AVERAGE: f64 = 3.0;
const TOO_MANY_RECENT_CANCELLATIONS: i64 = 3;

pub struct GuestTierService {
    store: Arc<dyn FactsStore>,
    verified: Arc<dyn VerificationChecker>,
}

impl GuestTierService {
    pub fn new(store: Arc<dyn FactsStore>, verified: Arc<dyn VerificationChecker>) -> Self {
        Self { store, verified }
    }

    pub async fn tier_of(&self, guest_id: Uuid) -> Result<Tier, Error> {
        let facts = self.store.facts(guest_id).await.map_err(Error::Facts)?;
        let current = self
            .verified
            .current_verification_id(guest_id)
            .await
            .map_err(Error::Verification)?;
        Ok(tier_for(Facts {
            id_verified: current.is_some(),
            ..facts
        }))
    }
}

pub fn tier_for(facts: Facts) -> Tier {
    if facts.banned
        || !facts.id_verified
        || facts.completed_stays < GOOD_MINIMUM_STAYS
        || has_bad_signal(facts)
    {
        return Tier::New;
    }
    if qualifies_for_top(facts) {
        return Tier::Top;
    }
    if qualifies_for_great(facts) {
        return Tier::Great;
    }
    Tier::Good
}

fn has_bad_signal(facts: Facts) -> bool {
    let low_rating = facts.review_count > 0 && facts.average_rating < LOWEST_ACCEPTABLE_AVERAGE;
    low_rating || facts.recent_cancellations >= TOO_MANY_RECENT_CANCELLATIONS
}

fn qualifies_for_great(facts: Facts) -> bool {
    facts.completed_stays >= GREAT_MINIMUM_STAYS
        && facts.review_count >= GREAT_MINIMUM_REVIEWS
        && facts.average_rating >= GREAT_MINIMUM_AVERAGE
        && facts.recent_cancellations == 0
}

fn qualifies_for_top(facts: Facts) -> bool {
    facts.completed_stays >= TOP_MINIMUM_STAYS
        && facts.review_count >= TOP_MINIMUM_REVIEWS
        && facts.average_rating >= TOP_MINIMUM_AVERAGE
        && facts.recent_cancellations == 0
}
