use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use crate::accounts::{self, Account, AccountStore, NameStore, PostgresAccountStore};
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::{db, testing};

struct Fixture {
    pool: PgPool,
    store: PostgresMessageStore,
    host: Uuid,
    guest: Uuid,
    listing: Uuid,
    conversation: Uuid,
}

async fn join(people: &PostgresAccountStore, name: &str, photo: &str) -> Uuid {
    let clerk_user_id = format!("clerk-{}", Uuid::new_v4());
    let id = accounts::deterministic_id(&clerk_user_id);
    people
        .ensure(&Account { id, clerk_user_id })
        .await
        .expect("ensure account");
    people.remember(id, name, photo).await.expect("remember");
    id
}

impl Fixture {
    async fn new() -> Option<Self> {
        let pool = testing::pool().await?;
        let people = PostgresAccountStore::new(pool.clone());
        let host = join(&people, "Luis H.", "https://img.clerk.com/luis").await;
        let guest = join(&people, "Maria S.", "https://img.clerk.com/maria").await;
        let input = CreateListingInput {
            title: "Photo House".to_owned(),
            description: "A complete listing used by the conversation photo test.".to_owned(),
            address: Address {
                line1: format!("1 Photo Way {}", testing::unique_street_code()),
                city: "Phoenix".to_owned(),
                country_code: "US".to_owned(),
                latitude: 33.4,
                longitude: -112.1,
                ..Address::default()
            },
            listing_type: ListingType::ENTIRE_PLACE,
            property_type: PropertyType::CABIN,
            max_guests: 4,
            minimum_age_to_book: 21,
            bedrooms: 2,
            beds: 2,
            bathrooms: 1.5,
            amenities: vec![Amenity::WIFI],
            ..CreateListingInput::default()
        };
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
            .create_listing(host, input)
            .await
            .expect("create listing")
            .id;
        let mut tx = db::user_tx(&pool, host).await.expect("begin");
        sqlx::query("UPDATE app.listings SET status = 'published', nightly_price_cents = 25000 WHERE id = $1")
            .bind(listing)
            .execute(&mut *tx)
            .await
            .expect("publish");
        tx.commit().await.expect("commit");
        let store = PostgresMessageStore::new(pool.clone());
        let target = OpenTarget {
            listing_id: listing,
            ..OpenTarget::default()
        };
        let conversation = store
            .open(guest, Uuid::new_v4(), target, Utc::now())
            .await
            .expect("open conversation");
        Some(Self {
            pool,
            store,
            host,
            guest,
            listing,
            conversation,
        })
    }

    async fn request_stay(&self, starts_in_days: i32) -> Uuid {
        let booking_id = Uuid::new_v4();
        let mut tx = db::user_tx(&self.pool, self.guest).await.expect("begin");
        sqlx::query(
            "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on)
			 VALUES ($1, $2, $3, 'requested', CURRENT_DATE + $4::integer, CURRENT_DATE + $4::integer + 2)",
        )
        .bind(booking_id)
        .bind(self.listing)
        .bind(self.guest)
        .bind(starts_in_days)
        .execute(&mut *tx)
        .await
        .expect("request stay");
        tx.commit().await.expect("commit");
        booking_id
    }

    async fn insert(
        &self,
        actor: Uuid,
        draft: &Draft,
        after: u64,
    ) -> Result<(Message, bool), Error> {
        self.store
            .insert(
                actor,
                self.conversation,
                draft,
                Utc::now() + Duration::from_secs(after),
            )
            .await
            .map(|(message, _, created)| (message, created))
    }

    async fn say(&self, actor: Uuid, text: &str, after: u64) -> Message {
        self.insert(actor, &draft(text), after)
            .await
            .expect("insert message")
            .0
    }

    async fn summary(&self, viewer: Uuid) -> Summary {
        self.store
            .get(viewer, self.conversation)
            .await
            .expect("get conversation")
    }

    async fn page(&self, viewer: Uuid) -> Vec<Message> {
        self.store
            .messages(viewer, self.conversation, None, 10)
            .await
            .expect("list messages")
    }
}

fn draft(text: &str) -> Draft {
    Draft {
        id: Uuid::new_v4(),
        body: text.to_owned(),
        ..Draft::default()
    }
}

#[tokio::test]
async fn both_sides_see_the_soonest_open_stay_on_the_conversation() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    fixture.request_stay(40).await;
    let soonest = fixture.request_stay(10).await;
    for person in [fixture.guest, fixture.host] {
        let summaries = fixture.store.list(person).await.expect("list");
        assert_eq!(summaries.len(), 1);
        let stay = summaries[0].stay.clone().expect("stay");
        assert_eq!(stay.booking_id, soonest);
        assert_eq!(stay.status, "requested");
        assert!(stay.starts_on < stay.ends_on);
    }
}

#[tokio::test]
async fn each_side_of_a_conversation_sees_the_other_persons_photo() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    for (viewer, wanted) in [
        (fixture.host, "https://img.clerk.com/maria"),
        (fixture.guest, "https://img.clerk.com/luis"),
    ] {
        assert_eq!(
            fixture.summary(viewer).await.counterparty_avatar_url,
            wanted
        );
    }
}

#[tokio::test]
async fn a_retried_send_with_the_same_id_stores_one_message() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let question = draft("Is early check-in possible?");

    let (first, created) = fixture
        .insert(fixture.guest, &question, 0)
        .await
        .expect("first insert");
    assert!(created);
    let (again, created) = fixture
        .insert(fixture.guest, &question, 0)
        .await
        .expect("retry");
    assert!(!created);
    assert_eq!(again.id, first.id);
    let reused = fixture.insert(fixture.host, &question, 0).await;
    assert!(matches!(reused, Err(Error::InvalidMessage(_))));
    assert_eq!(fixture.page(fixture.host).await.len(), 1);
}

#[tokio::test]
async fn replies_carry_a_preview_of_the_original() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let original = fixture.say(fixture.guest, "Do you have parking?", 0).await;

    let answer = Draft {
        reply_to_id: original.id,
        ..draft("Yes, two spots.")
    };
    let (reply, _) = fixture
        .insert(fixture.host, &answer, 1)
        .await
        .expect("reply");
    let wanted = Reply {
        id: original.id,
        sender_role: Role::Guest,
        body: original.body.clone(),
    };
    assert_eq!(reply.reply_to, Some(wanted));
    let unknown = Draft {
        reply_to_id: Uuid::new_v4(),
        ..draft("x")
    };
    let outcome = fixture.insert(fixture.host, &unknown, 0).await;
    assert!(matches!(outcome, Err(Error::MessageNotFound)));
}

#[tokio::test]
async fn only_the_sender_can_delete_and_the_preview_moves_back() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    fixture.say(fixture.guest, "first", 0).await;
    let second = fixture.say(fixture.guest, "oops", 1).await;

    let refused = fixture
        .store
        .delete(fixture.host, fixture.conversation, second.id)
        .await;
    assert!(matches!(refused, Err(Error::MessageNotFound)));
    fixture
        .store
        .delete(fixture.guest, fixture.conversation, second.id)
        .await
        .expect("delete");
    assert_eq!(
        fixture.summary(fixture.host).await.last_message_preview,
        "first"
    );
}

#[tokio::test]
async fn reactions_toggle_and_are_seen_by_both_sides() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let message = fixture.say(fixture.guest, "See you Friday", 0).await;
    let toggle = || {
        fixture.store.toggle_reaction(
            fixture.host,
            fixture.conversation,
            message.id,
            Uuid::new_v4(),
            "❤️",
            Utc::now(),
        )
    };

    let (reactions, _) = toggle().await.expect("add");
    assert_eq!(reactions.len(), 1);
    assert_eq!(reactions[0].role, Role::Host);
    let page = fixture.page(fixture.guest).await;
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].reactions.len(), 1);
    assert_eq!(page[0].reactions[0].emoji, "❤️");
    let (reactions, _) = toggle().await.expect("remove");
    assert!(reactions.is_empty());
}

#[tokio::test]
async fn reply_minutes_needs_three_replies_and_is_averaged() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let mut at = Utc::now() - Duration::from_secs(3600);
    let mut replies = Vec::new();
    for gap in [4, 6, 8] {
        for (actor, text, wait) in [
            (fixture.guest, "question", gap * 60),
            (fixture.host, "answer", 60),
        ] {
            fixture
                .store
                .insert(actor, fixture.conversation, &draft(text), at)
                .await
                .expect("insert");
            at += Duration::from_secs(wait);
        }
        replies.push(
            fixture
                .summary(fixture.guest)
                .await
                .counterparty_reply_minutes,
        );
    }
    assert_eq!(replies, [None, None, Some(6)]);
}

#[tokio::test]
async fn deleting_a_conversation_hides_it_only_for_that_person_until_someone_writes_again() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    fixture.say(fixture.guest, "Thanks for the stay", 0).await;
    assert!(fixture.summary(fixture.guest).await.can_delete);
    fixture
        .store
        .hide(
            fixture.guest,
            fixture.conversation,
            Utc::now() + Duration::from_secs(1),
        )
        .await
        .expect("hide");

    let lists = |viewer: Uuid| {
        let fixture = &fixture;
        async move {
            let summaries = fixture.store.list(viewer).await.expect("list");
            summaries
                .iter()
                .any(|summary| summary.id == fixture.conversation)
        }
    };
    assert!(!lists(fixture.guest).await);
    assert!(fixture.page(fixture.guest).await.is_empty());
    assert!(lists(fixture.host).await);
    assert_eq!(fixture.page(fixture.host).await.len(), 1);

    fixture.say(fixture.host, "Come back any time", 2).await;
    assert!(lists(fixture.guest).await);
    assert_eq!(fixture.page(fixture.guest).await.len(), 1);
}

#[tokio::test]
async fn pinning_a_conversation_is_only_for_the_person_who_pinned_it() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let pin = |pinned| {
        fixture
            .store
            .set_pinned(fixture.guest, fixture.conversation, pinned, Utc::now())
    };
    pin(true).await.expect("pin");
    assert!(fixture.summary(fixture.guest).await.pinned);
    assert!(!fixture.summary(fixture.host).await.pinned);
    pin(false).await.expect("unpin");
    assert!(!fixture.summary(fixture.guest).await.pinned);
}

#[tokio::test]
async fn a_conversation_without_any_booking_is_not_an_ended_stay() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let summary = fixture.summary(fixture.guest).await;
    assert!(!summary.stay_ended);
    assert_eq!(summary.stay, None);
}

#[tokio::test]
async fn an_open_stay_keeps_the_conversation_and_a_booking_opens_it_too() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let booking_id = fixture.request_stay(10).await;
    let target = OpenTarget {
        booking_id,
        ..OpenTarget::default()
    };
    let opened = fixture
        .store
        .open(fixture.host, Uuid::new_v4(), target, Utc::now())
        .await
        .expect("open by booking");
    assert_eq!(opened, fixture.conversation);
    let hidden = fixture
        .store
        .hide(fixture.guest, fixture.conversation, Utc::now())
        .await;
    assert!(matches!(hidden, Err(Error::StayStillOpen)));
    fixture
        .store
        .mark_read(fixture.host, fixture.conversation, Utc::now())
        .await
        .expect("mark read");
    let outsider = testing::signed_up_account(&fixture.pool).await;
    let refused = fixture
        .store
        .mark_read(outsider, fixture.conversation, Utc::now())
        .await;
    assert!(matches!(refused, Err(Error::ConversationNotFound)));
}

#[tokio::test]
async fn photos_and_stickers_are_stored_without_words() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let key = format!(
        "messages/{}/{}.checked",
        fixture.conversation,
        Uuid::new_v4()
    );
    let photo = Draft {
        id: Uuid::new_v4(),
        image_key: key.clone(),
        ..Draft::default()
    };
    let (stored, _, created) = fixture
        .store
        .insert(fixture.guest, fixture.conversation, &photo, Utc::now())
        .await
        .expect("insert photo");
    assert!(created);
    assert_eq!(stored.image_key, key);

    let sticker = Draft {
        id: Uuid::new_v4(),
        sticker: "wave".to_owned(),
        reply_to_id: photo.id,
        ..Draft::default()
    };
    let (stored, _, _) = fixture
        .store
        .insert(fixture.guest, fixture.conversation, &sticker, Utc::now())
        .await
        .expect("insert sticker");
    assert_eq!(stored.sticker, "wave");
    assert_eq!(stored.reply_to.expect("reply").body, "Photo");

    fixture
        .store
        .delete(fixture.guest, fixture.conversation, sticker.id)
        .await
        .expect("delete sticker");
    let summary = fixture
        .store
        .get(fixture.guest, fixture.conversation)
        .await
        .expect("summary");
    assert_eq!(summary.last_message_preview, "Photo");

    let (_, removed) = fixture
        .store
        .delete(fixture.guest, fixture.conversation, photo.id)
        .await
        .expect("delete photo");
    assert_eq!(removed, key);
}

#[tokio::test]
async fn a_guest_with_a_booking_can_message_the_host_and_get_an_answer() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let booking_id = fixture.request_stay(10).await;
    let target = OpenTarget {
        booking_id,
        ..OpenTarget::default()
    };
    let opened = fixture
        .store
        .open(fixture.guest, Uuid::new_v4(), target, Utc::now())
        .await
        .expect("open by booking");
    assert_eq!(opened, fixture.conversation);
    fixture.say(fixture.guest, "Is there parking?", 1).await;
    let summary = fixture.summary(fixture.host).await;
    assert_eq!(summary.unread_count, 1);
    assert_eq!(summary.last_message_preview, "Is there parking?");
    fixture.say(fixture.host, "Yes, two spots.", 2).await;
    let bodies: Vec<String> = fixture
        .page(fixture.guest)
        .await
        .into_iter()
        .map(|message| message.body)
        .collect();
    assert_eq!(bodies.len(), 2);
    assert!(bodies.contains(&"Yes, two spots.".to_owned()));
}
