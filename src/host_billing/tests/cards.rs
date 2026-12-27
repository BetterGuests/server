use std::sync::Arc;

use uuid::Uuid;

use super::super::*;
use super::database::{Database, database};
use super::fakes::FakeGateway;
use crate::testing;

struct Billing {
    database: Database,
    gateway: Arc<FakeGateway>,
    service: Service,
    host: Uuid,
}

async fn billing() -> Option<Billing> {
    let database = database().await?;
    let gateway = Arc::new(FakeGateway::default());
    gateway.state().customer_id = "cus_1".to_owned();
    let service = Service::new(Arc::new(database.store.clone()), gateway.clone());
    let host = testing::signed_up_account(&database.pool).await;
    service.start_card_setup(host).await.expect("customer");
    Some(Billing {
        database,
        gateway,
        service,
        host,
    })
}

impl Billing {
    async fn add(&self, method: &str, last4: &str, make_default: bool) -> Summary {
        self.gateway.state().setup = CardSetup {
            customer_id: "cus_1".to_owned(),
            payment_method_id: method.to_owned(),
            fingerprint: format!("print_{last4}"),
            card: Card {
                brand: "visa".to_owned(),
                last4: last4.to_owned(),
                exp_month: 4,
                exp_year: 2031,
            },
        };
        self.service
            .finish_card_setup(self.host, "seti_1", make_default)
            .await
            .expect("add card")
    }

    async fn listing_of(&self, booking_id: Uuid) -> Uuid {
        sqlx::query_scalar("SELECT listing_id FROM app.bookings WHERE id = $1")
            .bind(booking_id)
            .fetch_one(&self.database.admin)
            .await
            .expect("listing")
    }

    fn charged(&self) -> Vec<String> {
        self.gateway.state().charged_cards.clone()
    }
}

fn id_of(summary: &Summary, last4: &str) -> Uuid {
    summary
        .cards
        .iter()
        .find(|saved| saved.card.last4 == last4)
        .expect("card")
        .id
}

fn default_of(summary: &Summary) -> &str {
    let defaults: Vec<&SavedCard> = summary
        .cards
        .iter()
        .filter(|saved| saved.is_default)
        .collect();
    assert_eq!(defaults.len(), 1);
    assert_eq!(summary.card.as_ref(), Some(&defaults[0].card));
    &defaults[0].card.last4
}

#[tokio::test]
async fn a_host_keeps_many_cards_and_always_one() {
    let Some(billing) = billing().await else {
        return;
    };
    let host = billing.host;
    let first = billing.add("pm_a", "1111", false).await;
    assert_eq!(default_of(&first), "1111");
    let card_a = id_of(&first, "1111");
    assert!(matches!(
        billing.service.remove_card(host, card_a).await,
        Err(Error::DefaultCard)
    ));

    let both = billing.add("pm_b", "2222", false).await;
    assert_eq!((both.cards.len(), default_of(&both)), (2, "1111"));
    let card_b = id_of(&both, "2222");
    let switched = billing.service.make_default(host, card_b).await.unwrap();
    assert_eq!(default_of(&switched), "2222");
    let left = billing.service.remove_card(host, card_a).await.unwrap();
    assert_eq!((left.cards.len(), default_of(&left)), (1, "2222"));
    assert_eq!(billing.gateway.state().detached, ["pm_a"]);
    assert!(matches!(
        billing.service.remove_card(host, card_b).await,
        Err(Error::DefaultCard)
    ));
}

#[tokio::test]
async fn entering_the_same_card_again_refreshes_it() {
    let Some(billing) = billing().await else {
        return;
    };
    billing.add("pm_a", "1111", false).await;
    let again = billing.add("pm_a2", "1111", false).await;
    assert_eq!((again.cards.len(), default_of(&again)), (1, "1111"));
    assert_eq!(billing.gateway.state().detached, ["pm_a"]);
    let account = billing.database.store.account(billing.host).await.unwrap();
    assert_eq!(account.unwrap().payment_method_id, "pm_a2");
}

#[tokio::test]
async fn each_listing_pays_with_its_own_card() {
    let Some(billing) = billing().await else {
        return;
    };
    let host = billing.host;
    billing.add("pm_a", "1111", false).await;
    let card_b = id_of(&billing.add("pm_b", "2222", false).await, "2222");
    let own = billing.database.booking_for(host).await;
    let other = billing.database.booking_for(host).await;
    let listing = billing.listing_of(own).await;
    let chosen = billing
        .service
        .choose_listing_card(host, listing, Some(card_b))
        .await
        .unwrap();
    assert_eq!(chosen.listing_cards.get(&listing), Some(&card_b));

    for booking in [own, other] {
        billing
            .service
            .charge(host, booking, 40000, "usd")
            .await
            .unwrap();
    }
    let boost = OneOffCharge {
        host_id: host,
        listing_id: listing,
        amount_cents: 2495,
        currency: "usd".to_owned(),
        reference: "boost".to_owned(),
        ..OneOffCharge::default()
    };
    billing.service.charge_once(&boost).await.unwrap();
    assert_eq!(billing.charged(), ["pm_b", "pm_a", "pm_b"]);

    let removed = billing.service.remove_card(host, card_b).await.unwrap();
    assert!(removed.listing_cards.is_empty());
    billing.service.charge_once(&boost).await.unwrap();
    assert_eq!(billing.charged().last().unwrap(), "pm_a");
}

#[tokio::test]
async fn a_new_default_card_pays_a_fee_the_listing_card_refused() {
    let Some(billing) = billing().await else {
        return;
    };
    let host = billing.host;
    billing.add("pm_a", "1111", false).await;
    let card_b = id_of(&billing.add("pm_b", "2222", false).await, "2222");
    let booking = billing.database.booking_for(host).await;
    let listing = billing.listing_of(booking).await;
    billing
        .service
        .choose_listing_card(host, listing, Some(card_b))
        .await
        .unwrap();
    billing.gateway.state().declined_card = "pm_b".to_owned();
    billing
        .service
        .charge(host, booking, 40000, "usd")
        .await
        .unwrap();
    assert!(billing.service.on_hold(host).await.unwrap());

    let fixed = billing.add("pm_c", "3333", true).await;
    assert!(!fixed.on_hold);
    assert_eq!(billing.charged(), ["pm_c"]);
}

#[tokio::test]
async fn hosts_cannot_touch_each_others_cards_or_listings() {
    let (Some(ours), Some(theirs)) = (billing().await, billing().await) else {
        return;
    };
    let our_card = id_of(&ours.add("pm_a", "1111", false).await, "1111");
    let their_card = id_of(&theirs.add("pm_x", "9999", false).await, "9999");
    let our_listing = ours
        .listing_of(ours.database.booking_for(ours.host).await)
        .await;
    let their_listing = theirs
        .listing_of(theirs.database.booking_for(theirs.host).await)
        .await;
    let service = &ours.service;
    assert!(matches!(
        service.make_default(ours.host, their_card).await,
        Err(Error::CardNotFound)
    ));
    assert!(matches!(
        service.remove_card(ours.host, their_card).await,
        Err(Error::CardNotFound)
    ));
    assert!(matches!(
        service
            .choose_listing_card(ours.host, our_listing, Some(their_card))
            .await,
        Err(Error::CardNotFound)
    ));
    assert!(matches!(
        service
            .choose_listing_card(ours.host, their_listing, Some(our_card))
            .await,
        Err(Error::ListingNotFound)
    ));
}
