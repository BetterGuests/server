use std::sync::Arc;

use chrono::Utc;
use uuid::Uuid;

use super::super::*;
use super::database::World;
use crate::availability::{self, PostgresAvailabilityStore, Store as _};
use crate::bookings::{self, BookingService, DetailStore, PostgresBookingStore};
use crate::listings::{self, PostgresListingStore, PublishedListingReader};
use crate::messages::{self, OpenTarget, PostgresMessageStore, Store as _};

impl World {
    async fn publicly_listed(&self) -> bool {
        PostgresListingStore::new(self.pool.clone())
            .list_published()
            .await
            .expect("list published")
            .iter()
            .any(|listing| listing.id == self.listing_id)
    }

    async fn public_read_errors(&self) -> (Option<listings::Error>, Option<availability::Error>) {
        let page = PostgresListingStore::new(self.pool.clone())
            .get_published(self.listing_id)
            .await
            .err();
        let calendar = PostgresAvailabilityStore::new(self.pool.clone())
            .booked_ranges(self.listing_id, Utc::now(), 10)
            .await
            .err();
        (page, calendar)
    }

    async fn admin_listing(&self, team: Uuid) -> AdminListing {
        self.service
            .admin_listings(team)
            .await
            .unwrap()
            .into_iter()
            .find(|item| item.listing_id == self.listing_id)
            .expect("the listing is in the admin list")
    }
}

#[tokio::test]
async fn a_taken_down_listing_leaves_every_public_read_until_the_team_restores_it() {
    let Some(world) = World::new().await else {
        return;
    };
    let (team, _) = world.team().await;
    assert!(world.publicly_listed().await);
    world
        .service
        .pause_listing(team, world.listing_id, "Safety check")
        .await
        .unwrap();
    assert!(!world.publicly_listed().await);
    let (page, calendar) = world.public_read_errors().await;
    assert!(
        matches!(page, Some(listings::Error::ListingNotFound)),
        "{page:?}"
    );
    assert!(
        matches!(calendar, Some(availability::Error::ListingNotFound)),
        "{calendar:?}"
    );
    let enquiry = OpenTarget {
        listing_id: world.listing_id,
        ..OpenTarget::default()
    };
    let opened = PostgresMessageStore::new(world.pool.clone())
        .open(world.account().await, Uuid::new_v4(), enquiry, Utc::now())
        .await;
    assert!(
        matches!(opened, Err(messages::Error::ConversationNotFound)),
        "{opened:?}"
    );

    world
        .service
        .unpause_listing(team, world.listing_id)
        .await
        .unwrap();
    assert!(world.publicly_listed().await);
    let (page, calendar) = world.public_read_errors().await;
    assert!(
        page.is_none() && calendar.is_none(),
        "{page:?} {calendar:?}"
    );
}

#[tokio::test]
async fn an_automatic_pause_stays_visible_and_the_team_can_still_take_it_down() {
    let Some(world) = World::new().await else {
        return;
    };
    let (team, _) = world.team().await;
    for starts_in in [10, 20, 30] {
        let (booking, _) = world.book(starts_in, "confirmed").await;
        world.service.cancel(world.host, booking).await.unwrap();
    }
    let (page, _) = world.public_read_errors().await;
    assert!(
        page.is_none(),
        "an automatic pause hid the listing: {page:?}"
    );
    let listed = world.admin_listing(team).await;
    assert!(listed.paused && !listed.taken_down, "{listed:?}");

    world
        .service
        .pause_listing(team, world.listing_id, "Safety check")
        .await
        .expect("the team takes down an auto-paused listing");
    let (page, _) = world.public_read_errors().await;
    assert!(
        matches!(page, Some(listings::Error::ListingNotFound)),
        "{page:?}"
    );
    let listed = world.admin_listing(team).await;
    assert!(listed.taken_down, "{listed:?}");
    assert_eq!(listed.reason, "Safety check");
    let twice = world
        .service
        .pause_listing(team, world.listing_id, "Again")
        .await;
    assert!(matches!(twice, Err(Error::AlreadyPaused)), "{twice:?}");
}

#[tokio::test]
async fn a_host_cannot_approve_a_request_on_a_paused_listing() {
    let Some(world) = World::new().await else {
        return;
    };
    let (team, _) = world.team().await;
    let (requested, _) = world.book(10, "requested").await;
    let (retried, _) = world.book(20, "requested").await;
    world
        .update(
            "UPDATE app.bookings SET status = 'pending', decided_at = now() WHERE id = $1",
            retried,
        )
        .await;
    world
        .service
        .pause_listing(team, world.listing_id, "Safety check")
        .await
        .unwrap();
    let store = Arc::new(PostgresBookingStore::new(world.pool.clone()));
    let direct = store
        .decide(
            world.host,
            requested,
            bookings::Status::Pending,
            "",
            Utc::now(),
        )
        .await;
    assert!(
        matches!(direct, Err(bookings::Error::ListingPaused)),
        "{direct:?}"
    );
    let approvals = BookingService::new(store.clone()).with_details(store.clone());
    for booking in [requested, retried] {
        let approved = approvals.approve(world.host, booking).await;
        assert!(
            matches!(approved, Err(bookings::Error::ListingPaused)),
            "{approved:?}"
        );
    }
    store
        .decide(
            world.host,
            requested,
            bookings::Status::Declined,
            "Closed for repairs.",
            Utc::now(),
        )
        .await
        .expect("a host declines while paused");
    let declined = store.get(world.host, requested).await.unwrap();
    assert_eq!(declined.decline_reason, "Closed for repairs.");
}
