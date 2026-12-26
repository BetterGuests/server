use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use uuid::Uuid;

use super::super::*;
use super::http::{CreatorStub, body_of};
use super::stubs::*;
use crate::web::MaybeUser;

#[tokio::test]
async fn approve_confirms_the_request_and_tells_the_guest() {
    let fixture = approval_fixture();
    let approved = fixture
        .service
        .approve(fixture.detail.host_id, fixture.detail.booking.id)
        .await
        .unwrap();
    assert_eq!(fixture.details.decided_to(), Some(Status::Confirmed));
    assert_eq!(approved.booking.status, Status::Confirmed);
    let events = fixture.publisher.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, fixture.detail.booking.guest_id);
    assert_eq!(events[0].1, BOOKING_EVENT_KIND);
}

#[tokio::test]
async fn decline_tells_the_guest() {
    let fixture = approval_fixture();
    fixture
        .service
        .decline(fixture.detail.host_id, fixture.detail.booking.id, "")
        .await
        .unwrap();
    assert_eq!(fixture.details.decided_to(), Some(Status::Declined));
    assert_eq!(
        fixture.publisher.events()[0].2,
        BookingEvent {
            booking_id: fixture.detail.booking.id,
            status: Status::Declined
        }
    );
}

#[tokio::test]
async fn decline_keeps_the_trimmed_reason() {
    let fixture = approval_fixture();
    fixture
        .service
        .decline(
            fixture.detail.host_id,
            fixture.detail.booking.id,
            "  Away that week.\n",
        )
        .await
        .unwrap();
    assert_eq!(
        fixture.details.0.lock().unwrap().decided_reason,
        "Away that week."
    );
}

#[tokio::test]
async fn decline_refuses_an_overlong_reason() {
    let fixture = approval_fixture();
    let outcome = fixture
        .service
        .decline(
            fixture.detail.host_id,
            fixture.detail.booking.id,
            &"é".repeat(MAX_DECLINE_REASON_LENGTH + 1),
        )
        .await;
    assert!(matches!(outcome, Err(Error::DeclineReasonTooLong)));
    assert_eq!(fixture.details.decided_to(), None);
    assert!(fixture.publisher.events().is_empty());
}

#[tokio::test]
async fn a_decision_on_an_already_decided_booking_publishes_nothing() {
    let fixture = approval_fixture();
    fixture
        .details
        .change(|state| state.decide_fails = Some(|| Error::NotAwaitingApproval));
    let outcome = fixture
        .service
        .approve(fixture.detail.host_id, fixture.detail.booking.id)
        .await;
    assert!(matches!(outcome, Err(Error::NotAwaitingApproval)));
    assert!(fixture.publisher.events().is_empty());
}

#[tokio::test]
async fn cancel_tells_the_host() {
    let fixture = approval_fixture();
    let cancelled = fixture
        .service
        .cancel(fixture.detail.booking.guest_id, fixture.detail.booking.id)
        .await
        .unwrap();
    assert!(fixture.details.0.lock().unwrap().cancelled);
    assert_eq!(cancelled.booking.status, Status::Cancelled);
    let events = fixture.publisher.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, fixture.detail.host_id);
}

struct ResponderStub(Option<fn() -> Error>);

impl ResponderStub {
    fn answer(&self) -> Result<Detail, Error> {
        self.0
            .map_or_else(|| Ok(Detail::default()), |fails| Err(fails()))
    }
}

#[async_trait]
impl BookingResponder for ResponderStub {
    async fn approve(&self, _: Uuid, _: Uuid) -> Result<Detail, Error> {
        self.answer()
    }

    async fn decline(&self, _: Uuid, _: Uuid, _: &str) -> Result<Detail, Error> {
        self.answer()
    }

    async fn cancel(&self, _: Uuid, _: Uuid) -> Result<Detail, Error> {
        self.answer()
    }

    async fn continue_checkout(&self, _: Uuid, _: Uuid) -> Result<String, Error> {
        self.answer().map(|_| String::new())
    }
}

fn responding(fails: Option<fn() -> Error>) -> State<Arc<BookingApi>> {
    State(Arc::new(
        BookingApi::new(Arc::new(CreatorStub(None))).with_responder(Arc::new(ResponderStub(fails))),
    ))
}

async fn approve(id: &str, user: Option<Uuid>, fails: Option<fn() -> Error>) -> Response {
    approve_booking(responding(fails), MaybeUser(user), Path(id.to_owned())).await
}

#[tokio::test]
async fn approve_route_status_codes() {
    let id = Uuid::new_v4().to_string();
    let user = Some(Uuid::new_v4());
    type Case<'a> = (&'a str, Option<Uuid>, Option<fn() -> Error>, StatusCode);
    let cases: [Case; 7] = [
        (&id, user, None, StatusCode::OK),
        (&id, None, None, StatusCode::UNAUTHORIZED),
        ("nope", user, None, StatusCode::BAD_REQUEST),
        (
            &id,
            user,
            Some(|| Error::BookingNotFound),
            StatusCode::NOT_FOUND,
        ),
        (
            &id,
            user,
            Some(|| Error::NotAwaitingApproval),
            StatusCode::CONFLICT,
        ),
        (
            &id,
            user,
            Some(|| Error::PaymentsPaused),
            StatusCode::CONFLICT,
        ),
        (
            &id,
            user,
            Some(|| Error::Other(anyhow::anyhow!("boom"))),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ];
    for (id, user, fails, want) in cases {
        assert_eq!(approve(id, user, fails).await.status(), want);
    }
}

#[tokio::test]
async fn cancel_route_reports_an_uncancellable_booking_as_conflict() {
    let response = cancel_booking(
        responding(Some(|| Error::NotCancellable)),
        MaybeUser(Some(Uuid::new_v4())),
        Path(Uuid::new_v4().to_string()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
}

fn reading(state: DetailState) -> State<Arc<BookingApi>> {
    let details = DetailStub::holding(state);
    State(Arc::new(
        BookingApi::new(Arc::new(CreatorStub(None))).with_reader(Arc::new(ReaderStub(details))),
    ))
}

struct ReaderStub(Arc<DetailStub>);

#[async_trait]
impl BookingReader for ReaderStub {
    async fn get(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Detail, Error> {
        self.0.get(actor_id, booking_id).await
    }

    async fn list_for_guest(&self, guest_id: Uuid) -> Result<Vec<Detail>, Error> {
        self.0.list_for_guest(guest_id).await
    }

    async fn list_for_host(&self, host_id: Uuid) -> Result<Vec<Detail>, Error> {
        self.0.list_for_host(host_id).await
    }

    async fn list_requests_for_host(&self, host_id: Uuid) -> Result<Vec<Detail>, Error> {
        self.0.list_requests_for_host(host_id).await
    }
}

#[tokio::test]
async fn list_routes_return_an_empty_array_not_null() {
    let user = MaybeUser(Some(Uuid::new_v4()));
    for response in [
        list_my_bookings(reading(DetailState::default()), user).await,
        list_host_requests(reading(DetailState::default()), user).await,
        list_host_bookings(reading(DetailState::default()), user).await,
    ] {
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_of(response).await, "{\"bookings\":[]}\n");
    }
}

#[tokio::test]
async fn get_booking_maps_missing_to_not_found() {
    let response = get_booking(
        reading(DetailState {
            get_fails: Some(|| Error::BookingNotFound),
            ..DetailState::default()
        }),
        MaybeUser(Some(Uuid::new_v4())),
        Path(Uuid::new_v4().to_string()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[derive(Default)]
struct CalendarSyncStub(Mutex<Vec<Uuid>>);

#[async_trait]
impl CalendarSyncer for CalendarSyncStub {
    async fn sync_listing(&self, _: Uuid, listing_id: Uuid) -> anyhow::Result<()> {
        self.0.lock().unwrap().push(listing_id);
        Err(anyhow::anyhow!("calendar unreachable"))
    }
}

#[tokio::test]
async fn approve_rereads_the_listing_calendars_first() {
    let fixture = approval_fixture();
    let calendars = Arc::new(CalendarSyncStub::default());
    fixture
        .service
        .with_calendars(calendars.clone())
        .approve(fixture.detail.host_id, fixture.detail.booking.id)
        .await
        .unwrap();
    assert_eq!(
        *calendars.0.lock().unwrap(),
        [fixture.detail.booking.listing_id]
    );
    assert_eq!(fixture.details.decided_to(), Some(Status::Confirmed));
}

#[tokio::test]
async fn approve_refuses_a_host_without_a_current_id() {
    let fixture = approval_fixture();
    let outcome = fixture
        .service
        .with_verification(Arc::new(VerificationStub(Some(None))))
        .approve(fixture.detail.host_id, fixture.detail.booking.id)
        .await;
    assert!(matches!(outcome, Err(Error::HostIdRequired)));
    assert_eq!(fixture.details.decided_to(), None);
}

#[tokio::test]
async fn approve_by_a_non_host_is_not_found() {
    let fixture = approval_fixture();
    fixture
        .details
        .change(|state| state.detail.role = Role::Guest);
    let outcome = fixture
        .service
        .approve(fixture.detail.booking.guest_id, fixture.detail.booking.id)
        .await;
    assert!(matches!(outcome, Err(Error::BookingNotFound)));
}

#[tokio::test]
async fn approve_refuses_a_stay_whose_check_in_date_has_passed() {
    let fixture = approval_fixture();
    fixture
        .details
        .change(|state| state.detail.booking.starts_on = date(2026, 5, 20));
    let outcome = fixture
        .service
        .approve(fixture.detail.host_id, fixture.detail.booking.id)
        .await;
    assert!(matches!(outcome, Err(Error::StayAlreadyStarted)));
    assert_eq!(fixture.details.decided_to(), None);
}

#[tokio::test]
async fn approve_gives_a_late_same_day_request_one_hour_past_the_listings_midnight() {
    for (hour, minute, refused) in [(7, 30, false), (8, 0, true)] {
        let mut fixture = approval_fixture();
        fixture.service.now = Arc::new(at(2026, 6, 11, hour, minute));
        fixture.details.change(|state| {
            state.detail.booking.starts_on = date(2026, 6, 10);
            state.detail.listing_time_zone = "America/Los_Angeles".to_owned();
        });
        let outcome = fixture
            .service
            .approve(fixture.detail.host_id, fixture.detail.booking.id)
            .await;
        if refused {
            assert!(matches!(outcome, Err(Error::StayAlreadyStarted)));
        } else {
            assert!(outcome.is_ok(), "{outcome:?}");
        }
    }
}

struct Suspended(Uuid);

#[async_trait]
impl BanChecker for Suspended {
    async fn is_banned(&self, account_id: Uuid) -> Result<bool, crate::auth::BoxError> {
        Ok(account_id == self.0)
    }
}

#[tokio::test]
async fn a_request_from_a_banned_guest_cannot_be_approved_even_on_a_retry() {
    for status in [Status::Requested, Status::Confirmed] {
        let fixture = approval_fixture();
        fixture
            .details
            .change(|state| state.detail.booking.status = status);
        let guest_id = fixture.detail.booking.guest_id;
        let outcome = fixture
            .service
            .with_bans(Arc::new(Suspended(guest_id)))
            .approve(fixture.detail.host_id, fixture.detail.booking.id)
            .await;
        assert!(matches!(outcome, Err(Error::GuestBanned)), "{status:?}");
        assert_eq!(fixture.details.decided_to(), None);
        assert!(fixture.publisher.events().is_empty());
    }
}

#[tokio::test]
async fn approval_finishes_even_when_the_caller_gives_up() {
    use std::time::Duration;

    struct SlowFees(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);

    #[async_trait]
    impl HostFees for SlowFees {
        async fn charge(&self, _: Uuid, _: Uuid, _: i64, _: &str) -> anyhow::Result<()> {
            self.0.notify_one();
            tokio::time::sleep(Duration::from_millis(50)).await;
            self.1.notify_one();
            Ok(())
        }

        async fn ready(&self, _: Uuid) -> anyhow::Result<bool> {
            Ok(true)
        }
    }

    let fixture = approval_fixture();
    let started = Arc::new(tokio::sync::Notify::new());
    let charged = Arc::new(tokio::sync::Notify::new());
    let service = fixture
        .service
        .with_host_fees(Arc::new(SlowFees(started.clone(), charged.clone())));
    let (host_id, booking_id) = (fixture.detail.host_id, fixture.detail.booking.id);
    let caller = tokio::spawn(async move { service.approve(host_id, booking_id).await });
    started.notified().await;
    caller.abort();
    tokio::time::timeout(Duration::from_secs(5), charged.notified())
        .await
        .expect("the host fee was abandoned");
}
