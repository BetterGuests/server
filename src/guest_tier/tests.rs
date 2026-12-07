use std::sync::Arc;

use super::*;
use crate::testing;

fn verified_facts(stays: i64, reviews: i64, average: f64, cancellations: i64) -> Facts {
    Facts {
        id_verified: true,
        banned: false,
        completed_stays: stays,
        review_count: reviews,
        average_rating: average,
        recent_cancellations: cancellations,
    }
}

#[test]
fn tiers_follow_the_facts() {
    let banned = Facts {
        banned: true,
        ..verified_facts(10, 5, 5.0, 0)
    };
    let unverified = Facts {
        id_verified: false,
        ..verified_facts(10, 5, 5.0, 0)
    };
    for (name, facts, want) in [
        ("nothing known", Facts::default(), Tier::New),
        ("banned with a perfect record", banned, Tier::New),
        (
            "no verified ID with a perfect record",
            unverified,
            Tier::New,
        ),
        (
            "verified but no completed stay",
            verified_facts(0, 0, 0.0, 0),
            Tier::New,
        ),
        (
            "one stay and no reviews",
            verified_facts(1, 0, 0.0, 0),
            Tier::Good,
        ),
        (
            "one stay with a fair review",
            verified_facts(1, 1, 3.0, 0),
            Tier::Good,
        ),
        (
            "one stay with a poor review",
            verified_facts(1, 1, 2.5, 0),
            Tier::New,
        ),
        (
            "good stays but three recent cancellations",
            verified_facts(9, 5, 5.0, 3),
            Tier::New,
        ),
        (
            "two recent cancellations still good",
            verified_facts(2, 2, 5.0, 2),
            Tier::Good,
        ),
        (
            "three stays but only one review",
            verified_facts(3, 1, 5.0, 0),
            Tier::Good,
        ),
        (
            "three stays and two reviews just under 4.5",
            verified_facts(3, 2, 4.49, 0),
            Tier::Good,
        ),
        (
            "three stays and two reviews at 4.5",
            verified_facts(3, 2, 4.5, 0),
            Tier::Great,
        ),
        (
            "great record with one recent cancellation",
            verified_facts(5, 4, 4.9, 1),
            Tier::Good,
        ),
        (
            "seven stays with a perfect average",
            verified_facts(7, 7, 5.0, 0),
            Tier::Great,
        ),
        (
            "eight stays at 4.79",
            verified_facts(8, 8, 4.79, 0),
            Tier::Great,
        ),
        (
            "eight stays at 4.8",
            verified_facts(8, 8, 4.8, 0),
            Tier::Top,
        ),
        (
            "eight stays with a perfect average but one cancellation",
            verified_facts(8, 8, 5.0, 1),
            Tier::Good,
        ),
        (
            "eight stays with one review",
            verified_facts(8, 1, 5.0, 0),
            Tier::Good,
        ),
    ] {
        assert_eq!(tier_for(facts), want, "{name}");
    }
}

struct FactsStub(Option<Facts>);

#[async_trait]
impl FactsStore for FactsStub {
    async fn facts(&self, _: Uuid) -> anyhow::Result<Facts> {
        self.0.ok_or_else(|| anyhow::anyhow!("down"))
    }
}

struct VerifierStub(Option<bool>);

#[async_trait]
impl VerificationChecker for VerifierStub {
    async fn current_verification_id(&self, _: Uuid) -> anyhow::Result<Option<Uuid>> {
        let current = self.0.ok_or_else(|| anyhow::anyhow!("down"))?;
        Ok(current.then(Uuid::new_v4))
    }
}

fn service(facts: Option<Facts>, verified: Option<bool>) -> GuestTierService {
    GuestTierService::new(Arc::new(FactsStub(facts)), Arc::new(VerifierStub(verified)))
}

#[tokio::test]
async fn the_tier_uses_the_current_id_check() {
    let facts = verified_facts(9, 9, 5.0, 0);
    for (current, want) in [(true, Tier::Top), (false, Tier::New)] {
        let tier = service(Some(facts), Some(current))
            .tier_of(Uuid::new_v4())
            .await
            .unwrap();
        assert_eq!(tier, want);
    }
}

#[tokio::test]
async fn the_tier_fails_when_facts_cannot_be_read() {
    let unreadable = service(None, Some(true)).tier_of(Uuid::new_v4()).await;
    assert!(matches!(unreadable, Err(Error::Facts(_))));
    let unchecked = service(Some(Facts::default()), None)
        .tier_of(Uuid::new_v4())
        .await;
    assert!(matches!(unchecked, Err(Error::Verification(_))));
}

#[tokio::test]
async fn facts_for_an_account_with_no_history() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let guest = testing::signed_up_account(&pool).await;
    let facts = PostgresGuestTierStore::new(pool.clone())
        .facts(guest)
        .await
        .unwrap();
    assert_eq!(facts, Facts::default());
    let service = GuestTierService::new(
        Arc::new(PostgresGuestTierStore::new(pool)),
        Arc::new(VerifierStub(Some(true))),
    );
    assert_eq!(service.tier_of(guest).await.unwrap(), Tier::New);
}
