use std::time::Duration;

use chrono::Utc;
use uuid::Uuid;

use super::super::service::RENEWAL_RETRY_WINDOW;
use super::super::*;
use super::fakes::*;

fn due_boost(test: &Fixture, listing_id: Uuid, ended: Duration) -> Boost {
    let boost = Boost {
        id: Uuid::new_v4(),
        listing_id,
        host_id: test.host_id,
        tier_level: 2,
        currency: CURRENCY.to_owned(),
        status: STATUS_ACTIVE.to_owned(),
        auto_renew: true,
        ends_at: Utc::now() - ended,
        periods_paid: 1,
        ..Boost::default()
    };
    test.store.state().boosts.insert(boost.id, boost.clone());
    boost
}

#[tokio::test]
async fn closing_the_tab_still_gives_a_paid_boost() {
    let test = ready();
    {
        let mut purchase = std::pin::pin!(test.purchase("featured", true));
        std::future::poll_fn(|context| {
            let _ = std::future::Future::poll(purchase.as_mut(), context);
            std::task::Poll::Ready(())
        })
        .await;
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while test.store.state().boosts.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the boost was saved");
    assert_eq!(test.charger.state().amounts.len(), 1);
}

#[tokio::test]
async fn a_renewal_with_an_unknown_outcome_is_tried_again_then_ended() {
    let test = ready();
    test.charger.state().fails = Some(ChargeFails::Unknown);
    let recent = due_boost(&test, test.listing_id, Duration::from_secs(60));
    let old = due_boost(
        &test,
        Uuid::new_v4(),
        RENEWAL_RETRY_WINDOW + Duration::from_secs(3600),
    );
    test.service.renew().await.unwrap();
    assert_eq!(test.store.boost(recent.id).status, STATUS_ACTIVE);
    assert_eq!(test.store.boost(old.id).status, STATUS_ENDED);
    test.service.renew().await.unwrap();
    let tries = test
        .charger
        .state()
        .references
        .iter()
        .filter(|reference| **reference == format!("boost-{}-2", recent.id))
        .count();
    assert_eq!(tries, 2);
}

#[tokio::test]
async fn a_temporary_failure_does_not_end_a_boost_but_a_declined_card_does() {
    let test = ready();
    let boost = due_boost(&test, test.listing_id, Duration::from_secs(60));
    test.charger.state().fails = Some(ChargeFails::Unavailable);
    test.service.renew().await.unwrap();
    assert_eq!(test.store.boost(boost.id).status, STATUS_ACTIVE);

    test.charger.state().fails = Some(ChargeFails::Declined);
    test.service.renew().await.unwrap();
    assert_eq!(test.store.boost(boost.id).status, STATUS_ENDED);
}
