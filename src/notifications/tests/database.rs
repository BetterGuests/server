use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::messages::{Draft, MessageService, OpenTarget, PostgresMessageStore};
use crate::{db, testing};

pub(super) async fn listing(
    pool: &PgPool,
    host: Uuid,
    title: &str,
    line1: &str,
    city: &str,
) -> Uuid {
    let input = CreateListingInput {
        title: title.to_owned(),
        description: "A complete listing used by the notification tests.".to_owned(),
        address: Address {
            line1: line1.to_owned(),
            city: city.to_owned(),
            country_code: "US".to_owned(),
            latitude: 33.4,
            longitude: -112.1,
            ..Address::default()
        },
        listing_type: ListingType::ENTIRE_PLACE,
        property_type: PropertyType::HOUSE,
        max_guests: 4,
        minimum_age_to_book: 21,
        bedrooms: 2,
        beds: 2,
        bathrooms: 1.5,
        amenities: vec![Amenity::WIFI],
        ..CreateListingInput::default()
    };
    ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
        .create_listing(host, input)
        .await
        .expect("create listing")
        .id
}

async fn publish(pool: &PgPool, host: Uuid, statement: &'static str, listing_id: Uuid) {
    let mut tx = db::user_tx(pool, host).await.expect("begin");
    sqlx::query(statement)
        .bind(listing_id)
        .execute(&mut *tx)
        .await
        .expect("publish listing");
    tx.commit().await.expect("commit");
}

const PUBLISH: &str = "UPDATE app.listings SET status = 'published' WHERE id = $1";
const PUBLISH_PRICED: &str =
    "UPDATE app.listings SET status = 'published', nightly_price_cents = 10000 WHERE id = $1";

async fn administer(admin: &PgPool, statement: &'static str, id: Uuid) {
    sqlx::query(statement)
        .bind(id)
        .execute(admin)
        .await
        .expect(statement);
}

fn street(prefix: &str) -> String {
    format!("{prefix} {}", testing::unique_street_code())
}

#[tokio::test]
async fn an_unread_message_is_emailed_once_and_stops_after_unsubscribing() {
    let (Some(pool), Some(admin)) = (testing::pool().await, testing::superuser_pool().await) else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let guest = testing::signed_up_account(&pool).await;
    let listing_id = listing(
        &pool,
        host,
        "Mail Test House",
        &street("3 Mail Way"),
        "Phoenix",
    )
    .await;
    publish(&pool, host, PUBLISH, listing_id).await;
    let messages = MessageService::new(Arc::new(PostgresMessageStore::new(pool.clone())));
    let conversation = messages
        .open(
            guest,
            OpenTarget {
                listing_id,
                ..OpenTarget::default()
            },
        )
        .await
        .expect("open conversation")
        .id;
    let send = async || {
        let draft = Draft {
            id: Uuid::new_v4(),
            body: "Is there parking?".to_owned(),
            ..Draft::default()
        };
        messages
            .send(guest, conversation, draft)
            .await
            .expect("send");
    };
    let store = PostgresNotificationStore::new(pool.clone());
    let waiting = async || -> Vec<PendingEmail> {
        store
            .awaiting_email(200, true)
            .await
            .expect("awaiting email")
            .into_iter()
            .filter(|item| item.conversation_id == conversation)
            .collect()
    };

    send().await;
    assert_eq!(waiting().await, vec![]);
    administer(
        &admin,
        "UPDATE app.messages SET created_at = created_at - interval '10 minutes' WHERE conversation_id = $1",
        conversation,
    )
    .await;
    let due = waiting().await;
    assert_eq!(due.len(), 1, "{due:?}");
    assert_eq!(due[0].account_id, host);
    assert!(due[0].as_host);
    assert_eq!(due[0].category, "messages");
    store
        .record_email_attempt(due[0].notification_id, true)
        .await
        .expect("record attempt");
    send().await;
    assert_eq!(waiting().await, vec![]);
    assert!(
        store
            .unsubscribe(due[0].unsubscribe, "messages")
            .await
            .expect("unsubscribe")
    );
    for statement in [
        "UPDATE app.conversations SET host_read_at = now() - interval '5 minutes' WHERE id = $1",
        "UPDATE app.messages SET created_at = now() - interval '6 minutes' WHERE conversation_id = $1",
        "UPDATE app.conversations SET host_read_at = now() - interval '8 minutes' WHERE id = $1",
    ] {
        administer(&admin, statement, conversation).await;
    }
    assert_eq!(waiting().await, vec![]);
}

#[tokio::test]
async fn only_the_people_on_a_booking_read_its_email_details() {
    let (Some(pool), Some(admin)) = (testing::pool().await, testing::superuser_pool().await) else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let guest = testing::signed_up_account(&pool).await;
    let stranger = testing::signed_up_account(&pool).await;
    let line1 = street("9 Booking Way");
    let listing_id = listing(&pool, host, "Booking Mail House", &line1, "Phoenix").await;
    publish(&pool, host, PUBLISH_PRICED, listing_id).await;
    let booking_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on)
		 VALUES ($1, $2, $3, 'pending', current_date + 30, current_date + 33)",
    )
    .bind(booking_id)
    .bind(listing_id)
    .bind(guest)
    .execute(&admin)
    .await
    .expect("insert booking");
    let store = PostgresNotificationStore::new(pool.clone());
    let read = async |account| {
        store
            .email_booking(booking_id, account)
            .await
            .expect("email booking")
    };

    assert_eq!(read(stranger).await, None);
    let waiting = read(guest).await.expect("guest details");
    assert!(!waiting.is_host);
    assert_eq!(waiting.address_line1, "");
    assert_eq!(waiting.nightly_cents, 10000);
    administer(
        &admin,
        "UPDATE app.bookings SET status = 'confirmed' WHERE id = $1",
        booking_id,
    )
    .await;
    let confirmed = read(guest).await.expect("confirmed details");
    assert_eq!(confirmed.address_line1, line1);
    assert!(!confirmed.has_photo);
    assert!(read(host).await.expect("host details").is_host);
}

#[tokio::test]
async fn picks_follow_only_opted_in_searches() {
    let (Some(pool), Some(admin)) = (testing::pool().await, testing::superuser_pool().await) else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let guest = testing::signed_up_account(&pool).await;
    let city = street("Picktown");
    let listing_id = listing(&pool, host, "Picked House", &street("5 Pick Way"), &city).await;
    publish(&pool, host, PUBLISH_PRICED, listing_id).await;
    let store = PostgresNotificationStore::new(pool.clone());
    let mine = async || -> Vec<Digest> {
        administer(
            &admin,
            "UPDATE app.member_interests SET seen_at = seen_at - interval '7 hours' WHERE account_id = $1 AND seen_at > now() - interval '1 hour'",
            guest,
        )
        .await;
        store
            .picks_due(50)
            .await
            .expect("picks due")
            .into_iter()
            .filter(|digest| digest.account_id == guest)
            .collect()
    };
    let subject = format!("{city}, az");
    let search = async || {
        store
            .save_interest(guest, "search", &subject)
            .await
            .expect("save interest");
    };

    search().await;
    assert_eq!(mine().await, vec![]);
    store
        .save_preferences(guest, EmailPreferences { picks: true })
        .await
        .expect("opt in");
    search().await;
    let due = mine().await;
    assert_eq!(due.len(), 1, "{due:?}");
    assert_eq!(due[0].picks.len(), 1, "{due:?}");
    assert_eq!(due[0].picks[0].listing_id, listing_id);
    store
        .record_picks_attempt(guest, true)
        .await
        .expect("record picks");
    search().await;
    assert_eq!(mine().await, vec![]);
    assert!(
        store
            .unsubscribe(due[0].unsubscribe, "picks")
            .await
            .expect("unsubscribe")
    );
    let preferences = store.preferences(guest).await.expect("preferences");
    let kept: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.member_interests WHERE account_id = $1")
            .bind(guest)
            .fetch_one(&admin)
            .await
            .expect("count interests");
    assert!(!preferences.picks);
    assert_eq!(kept, 0);
}

#[tokio::test]
async fn emails_that_cannot_be_sent_do_not_take_a_place_in_the_batch() {
    let (Some(pool), Some(admin)) = (testing::pool().await, testing::superuser_pool().await) else {
        return;
    };
    let account = testing::signed_up_account(&pool).await;
    let street = street("8 Batch Way");
    let listing_id = listing(&pool, account, "Batch House", &street, "Phoenix").await;
    let mut ids = Vec::new();
    for kind in ["review_published", "booking_confirmed"] {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO app.notifications (id, account_id, kind, title, body, listing_id) VALUES ($1, $2, $3, 'T', 'B', $4)",
        )
        .bind(id)
        .bind(account)
        .bind(kind)
        .bind(listing_id)
        .execute(&admin)
        .await
        .unwrap();
        ids.push(id);
    }
    let store = PostgresNotificationStore::new(pool.clone());
    let mine = |waiting: Vec<PendingEmail>| {
        let kinds: Vec<Uuid> = waiting
            .into_iter()
            .map(|email| email.notification_id)
            .filter(|id| ids.contains(id))
            .collect();
        kinds
    };

    let all = mine(store.awaiting_email(200, true).await.unwrap());
    let sendable = mine(store.awaiting_email(200, false).await.unwrap());

    assert_eq!(all.len(), 2);
    assert_eq!(sendable, [ids[1]]);
    sqlx::query("DELETE FROM app.notifications WHERE account_id = $1")
        .bind(account)
        .execute(&admin)
        .await
        .unwrap();
}
