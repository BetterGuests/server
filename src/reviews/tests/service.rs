use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use std::sync::Arc;
use uuid::Uuid;

use super::super::*;

#[derive(Default)]
pub(super) struct StoreStub {
    pub booking: Mutex<Booking>,
    pub found: Vec<Review>,
    pub booking_missing: bool,
    pub already_reviewed: bool,
    pub inserted: Mutex<Vec<NewReview>>,
    pub published: AtomicUsize,
}

#[async_trait]
impl Store for StoreStub {
    async fn booking(&self, _: Uuid, _: Uuid) -> Result<Booking, Error> {
        if self.booking_missing {
            return Err(Error::BookingNotFound);
        }
        Ok(self.booking.lock().unwrap().clone())
    }

    async fn insert(&self, _: Uuid, review: &NewReview) -> Result<(), Error> {
        self.inserted.lock().unwrap().push(review.clone());
        if self.already_reviewed {
            return Err(Error::ReviewAlreadyExists);
        }
        Ok(())
    }

    async fn for_booking(&self, _: Uuid, _: Uuid) -> Result<Vec<Review>, Error> {
        Ok(self.found.clone())
    }

    async fn for_listing(&self, _: Uuid, _: i64) -> Result<ListingReviews, Error> {
        Ok(ListingReviews {
            reviews: vec![Review {
                rating: 4,
                comment: "Nice".to_owned(),
                ..Review::default()
            }],
            ..ListingReviews::default()
        })
    }

    async fn for_listings(&self, _: &[Uuid], _: i64) -> Result<Vec<Review>, Error> {
        Ok(Vec::new())
    }

    async fn about_guest(&self, _: Uuid, _: Uuid, _: i64) -> Result<GuestReviews, Error> {
        Ok(GuestReviews {
            reviews: vec![Review {
                rating: 4,
                comment: "Tidy".to_owned(),
                ..Review::default()
            }],
            ..GuestReviews::default()
        })
    }

    async fn conversation_guest(&self, _: Uuid, _: Uuid) -> Result<ConversationGuest, Error> {
        Err(Error::ConversationNotFound)
    }

    async fn pending(
        &self,
        _: Uuid,
        _: DateTime<Utc>,
        _: i64,
    ) -> Result<Vec<PendingReview>, Error> {
        Ok(Vec::new())
    }

    async fn publish_due(&self) -> Result<i64, Error> {
        self.published.fetch_add(1, Ordering::SeqCst);
        Ok(0)
    }
}

pub(super) fn completed_stay(finished: DateTime<Utc>) -> StoreStub {
    StoreStub {
        booking: Mutex::new(Booking {
            booking_id: Uuid::new_v4(),
            listing_id: Uuid::new_v4(),
            guest_id: Uuid::new_v4(),
            host_id: Uuid::new_v4(),
            guest_name: "Maria S.".to_owned(),
            host_name: "Dana".to_owned(),
            status: "completed".to_owned(),
            completed_at: Some(finished),
            ..Booking::default()
        }),
        ..StoreStub::default()
    }
}

fn recently_completed() -> StoreStub {
    completed_stay(Utc::now() - TimeDelta::hours(1))
}

fn input(booking: &Booking) -> CreateReviewInput {
    CreateReviewInput {
        booking_id: booking.booking_id,
        rating: 5,
        comment: "  Great stay  ".to_owned(),
        categories: None,
    }
}

fn with_store(store: StoreStub) -> (ReviewService, Arc<StoreStub>, Booking) {
    let booking = store.booking.lock().unwrap().clone();
    let store = Arc::new(store);
    (ReviewService::new(store.clone()), store, booking)
}

#[tokio::test]
async fn guest_review_goes_to_the_listing_under_the_guests_name() {
    let (service, store, booking) = with_store(recently_completed());
    let review = service
        .create_review(booking.guest_id, input(&booking))
        .await
        .unwrap();
    assert_eq!(review.author_role, Role::Guest);
    assert_eq!(review.author_name, "Maria S.");
    assert_eq!(review.comment, "Great stay");
    assert_eq!(store.inserted.lock().unwrap().len(), 1);
    assert_eq!(store.published.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn host_review_is_about_the_guest() {
    let (service, store, booking) = with_store(recently_completed());
    let review = service
        .create_review(booking.host_id, input(&booking))
        .await
        .unwrap();
    assert_eq!(review.author_role, Role::Host);
    assert_eq!(review.author_name, "Dana");
    assert_eq!(store.inserted.lock().unwrap()[0].guest_id, booking.guest_id);
}

#[derive(Clone, Copy, Debug)]
enum Rejection {
    RatingTooHigh,
    BlankComment,
    NullByte,
    CategoryTooHigh,
    HostSendsCategories,
    StayStillGoing,
    Stranger,
    WindowPassed,
    AlreadyReviewed,
}

#[tokio::test]
async fn create_review_rejections() {
    let scored = |value| {
        Some(Categories {
            value: Some(value),
            ..Categories::default()
        })
    };
    for case in [
        Rejection::RatingTooHigh,
        Rejection::BlankComment,
        Rejection::NullByte,
        Rejection::CategoryTooHigh,
        Rejection::HostSendsCategories,
        Rejection::StayStillGoing,
        Rejection::Stranger,
        Rejection::WindowPassed,
        Rejection::AlreadyReviewed,
    ] {
        let mut store = recently_completed();
        let booking = store.booking.lock().unwrap().clone();
        let mut request = input(&booking);
        let mut actor = booking.guest_id;
        match case {
            Rejection::RatingTooHigh => request.rating = 6,
            Rejection::BlankComment => request.comment = "   ".to_owned(),
            Rejection::NullByte => request.comment = "nice\0stay".to_owned(),
            Rejection::CategoryTooHigh => request.categories = scored(6),
            Rejection::HostSendsCategories => {
                request.categories = scored(4);
                actor = booking.host_id;
            }
            Rejection::StayStillGoing => {
                let mut stay = store.booking.lock().unwrap();
                stay.status = "confirmed".to_owned();
                stay.completed_at = None;
            }
            Rejection::Stranger => {
                store.booking_missing = true;
                actor = Uuid::new_v4();
            }
            Rejection::WindowPassed => {
                store.booking.lock().unwrap().completed_at =
                    Some(Utc::now() - REVIEW_WINDOW - TimeDelta::minutes(1));
            }
            Rejection::AlreadyReviewed => store.already_reviewed = true,
        }
        let service = ReviewService::new(Arc::new(store));
        let error = service.create_review(actor, request).await.unwrap_err();
        let matched = match case {
            Rejection::StayStillGoing | Rejection::Stranger => {
                matches!(error, Error::BookingNotReviewable)
            }
            Rejection::WindowPassed => matches!(error, Error::ReviewWindowClosed),
            Rejection::AlreadyReviewed => matches!(error, Error::ReviewAlreadyExists),
            _ => matches!(error, Error::InvalidReview(_)),
        };
        assert!(matched, "{case:?}: {error}");
    }
}

#[tokio::test]
async fn the_other_sides_review_stays_hidden_until_published() {
    let mut store = recently_completed();
    store.found = vec![Review {
        author_role: Role::Host,
        comment: "secret".to_owned(),
        ..Review::default()
    }];
    let (service, _, booking) = with_store(store);
    let result = service
        .for_booking(booking.guest_id, booking.booking_id)
        .await
        .unwrap();
    assert_eq!(result.theirs, None);
    assert!(result.can_review);
    assert_eq!(result.subject_name, "Dana");
}

#[tokio::test]
async fn only_the_hosts_review_is_checked_for_contact_details() {
    let (service, store, booking) = with_store(recently_completed());
    let request = CreateReviewInput {
        comment: "Great stay, text 865-555-1234".to_owned(),
        ..input(&booking)
    };

    let blocked = service
        .create_review(booking.host_id, request.clone())
        .await;
    assert!(matches!(blocked, Err(Error::InvalidReview(_))));
    assert!(store.inserted.lock().unwrap().is_empty());
    service
        .create_review(booking.guest_id, request)
        .await
        .unwrap();
}
