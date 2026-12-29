use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use uuid::Uuid;

use super::super::service::validate_create_input;
use super::super::*;
use super::stubs::*;
use crate::listings::{BoxError, HostPms};

#[tokio::test]
async fn create_booking_validation() {
    let june10 = date(2026, 6, 10);
    let listing = Uuid::new_v4();
    let cases = [
        ("valid range", listing, june10, date(2026, 6, 15), false),
        (
            "missing listing",
            Uuid::nil(),
            june10,
            date(2026, 6, 15),
            true,
        ),
        (
            "ends before starts",
            listing,
            date(2026, 6, 15),
            june10,
            true,
        ),
        ("same day", listing, june10, june10, true),
        (
            "starts in the past",
            listing,
            date(2026, 5, 1),
            date(2026, 5, 5),
            true,
        ),
        ("exceeds max stay", listing, june10, later(june10, 93), true),
    ];
    for (name, listing_id, starts_on, ends_on, refused) in cases {
        let outcome = service_with(Arc::default())
            .create_booking(
                Uuid::new_v4(),
                CreateBookingInput {
                    listing_id,
                    starts_on,
                    ends_on,
                    expected_total_cents: None,
                    can_take_payment: false,
                },
            )
            .await;
        if refused {
            assert!(
                matches!(outcome, Err(Error::InvalidBooking(_))),
                "{name}: {outcome:?}"
            );
        } else {
            assert!(outcome.is_ok(), "{name}: {outcome:?}");
        }
    }
}

#[tokio::test]
async fn create_booking_accepts_today_until_the_listings_own_day_ends() {
    let cases = [
        ("America/Los_Angeles", (3, 0), false),
        ("America/Los_Angeles", (6, 59), false),
        ("America/Los_Angeles", (7, 0), true),
        ("America/New_York", (4, 30), true),
        ("Pacific/Honolulu", (9, 0), false),
    ];
    for (time_zone, (hour, minute), refused) in cases {
        let mut service = service_with(Arc::new(StoreStub {
            time_zone,
            ..StoreStub::default()
        }));
        service.now = Arc::new(at(2026, 6, 11, hour, minute));
        let outcome = service
            .create_booking(Uuid::new_v4(), stay(date(2026, 6, 10), 1))
            .await;
        if refused {
            assert!(
                matches!(outcome, Err(Error::InvalidBooking(_))),
                "{time_zone} {hour}:{minute}: {outcome:?}"
            );
        } else {
            assert!(outcome.is_ok(), "{time_zone} {hour}:{minute}: {outcome:?}");
        }
    }
}

#[tokio::test]
async fn create_booking_stops_when_the_listing_cannot_be_read() {
    let store = Arc::new(StoreStub {
        fails_rules: Some(|| Error::ListingPaused),
        ..StoreStub::default()
    });
    let outcome = service_with(store.clone())
        .create_booking(Uuid::new_v4(), stay(date(2026, 6, 10), 1))
        .await;
    assert!(matches!(outcome, Err(Error::ListingPaused)));
    assert_eq!(store.created(), None);
}

#[tokio::test]
async fn a_place_waiting_for_its_calendar_takes_no_request() {
    let store = Arc::new(StoreStub {
        awaits_calendar: true,
        ..StoreStub::default()
    });
    let outcome = service_with(store.clone())
        .create_booking(Uuid::new_v4(), stay(date(2026, 6, 10), 2))
        .await;
    assert!(matches!(outcome, Err(Error::ListingPaused)));
    assert_eq!(store.created(), None);
}

struct CheckoutPages(bool);

#[async_trait]
impl HostPms for CheckoutPages {
    async fn connected(&self, _: Uuid) -> Result<bool, BoxError> {
        Ok(true)
    }

    async fn has_checkout_page(&self, _: Uuid) -> Result<bool, BoxError> {
        Ok(self.0)
    }
}

#[tokio::test]
async fn a_place_with_the_hosts_checkout_page_takes_no_request_here() {
    for on_host_page in [true, false] {
        let store = Arc::new(StoreStub::default());
        let outcome = service_with(store.clone())
            .with_property_systems(Arc::new(CheckoutPages(on_host_page)))
            .create_booking(Uuid::new_v4(), stay(date(2026, 6, 10), 2))
            .await;
        assert_eq!(
            matches!(outcome, Err(Error::HostCheckoutOnly)),
            on_host_page
        );
        assert_eq!(store.created().is_none(), on_host_page);
    }
}

#[tokio::test]
async fn create_booking_sets_guest_and_requested_status() {
    let store = Arc::new(StoreStub::default());
    let guest_id = Uuid::new_v4();
    let input = stay(date(2026, 6, 10), 5);
    let created = service_with(store.clone())
        .create_booking(guest_id, input)
        .await
        .unwrap();
    assert_eq!(created.guest_id, guest_id);
    assert_eq!(created.listing_id, input.listing_id);
    assert_eq!(created.status, Status::Requested);
    assert_eq!(store.created(), Some(created));
}

#[tokio::test]
async fn create_booking_returns_store_errors() {
    let cases: [fn() -> Error; 2] = [
        || Error::Other(anyhow::anyhow!("database unavailable")),
        || Error::BookingOverlaps,
    ];
    for fails in cases {
        let service = service_with(Arc::new(StoreStub {
            fails_create: Some(fails),
            ..StoreStub::default()
        }));
        let error = service
            .create_booking(Uuid::new_v4(), stay(date(2026, 6, 10), 5))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), fails().to_string());
    }
}

fn future_stay() -> CreateBookingInput {
    stay(date(2026, 7, 1), 3)
}

#[tokio::test]
async fn create_booking_attaches_the_current_verification() {
    let store = Arc::new(StoreStub::default());
    let verification_id = Uuid::new_v4();
    let service = service_with(store.clone())
        .with_verification(Arc::new(VerificationStub(Some(Some(verification_id)))));
    let created = service
        .create_booking(Uuid::new_v4(), future_stay())
        .await
        .unwrap();
    assert_eq!(created.verification_id, Some(verification_id));
    assert_eq!(
        store.created().unwrap().verification_id,
        Some(verification_id)
    );
}

#[tokio::test]
async fn create_booking_requires_a_current_verification() {
    let store = Arc::new(StoreStub::default());
    let service =
        service_with(store.clone()).with_verification(Arc::new(VerificationStub(Some(None))));
    let outcome = service.create_booking(Uuid::new_v4(), future_stay()).await;
    assert!(matches!(outcome, Err(Error::VerificationRequired)));
    assert_eq!(store.created(), None);
}

#[tokio::test]
async fn create_booking_surfaces_a_verification_lookup_failure() {
    let service = service_with(Arc::default()).with_verification(Arc::new(VerificationStub(None)));
    let error = service
        .create_booking(Uuid::new_v4(), future_stay())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Check("check verification", _)));
    assert_eq!(error.to_string(), "check verification: boom");
}

#[tokio::test]
async fn a_stay_shorter_than_the_host_allows_is_refused() {
    for (nights, refused) in [(2, true), (3, false), (4, false)] {
        let service = service_with(Arc::new(StoreStub {
            minimum_nights: 3,
            ..StoreStub::default()
        }));
        let outcome = service
            .create_booking(Uuid::new_v4(), stay(date(2026, 6, 10), nights))
            .await;
        if refused {
            assert_eq!(
                outcome.unwrap_err().to_string(),
                "this place needs a longer stay: at least 3 nights"
            );
        } else {
            assert!(outcome.is_ok(), "{nights} nights: {outcome:?}");
        }
    }
}

#[tokio::test]
async fn a_booking_cannot_hold_dates_far_ahead_or_stack_open_requests() {
    let request = async |days_ahead, open_requests| {
        let input = stay(later(date(2026, 6, 1), days_ahead), 2);
        validate_create_input(&input).unwrap();
        service_with(Arc::new(StoreStub {
            time_zone: "UTC",
            open_requests,
            ..StoreStub::default()
        }))
        .refuse_against_listing_rules(Uuid::new_v4(), &input, false)
        .await
    };
    assert!(request(MAX_DAYS_AHEAD, MAX_OPEN_REQUESTS - 1).await.is_ok());
    assert!(matches!(
        request(MAX_DAYS_AHEAD + 1, 0).await,
        Err(Error::InvalidBooking(_))
    ));
    assert!(matches!(
        request(10, MAX_OPEN_REQUESTS).await,
        Err(Error::TooManyOpenRequests)
    ));
}

struct DiscountsStub(Option<i64>);

#[async_trait]
impl GuestDiscounts for DiscountsStub {
    async fn percent_for(&self, _: Uuid, _: Uuid) -> anyhow::Result<i64> {
        self.0.ok_or_else(|| anyhow::anyhow!("down"))
    }
}

fn discount_store() -> Arc<StoreStub> {
    Arc::new(StoreStub {
        time_zone: "UTC",
        minimum_nights: 1,
        ..StoreStub::default()
    })
}

#[tokio::test]
async fn create_booking_carries_the_guest_discount_to_the_store() {
    let store = discount_store();
    service_with(store.clone())
        .with_discounts(Arc::new(DiscountsStub(Some(10))))
        .create_booking(Uuid::new_v4(), stay(date(2026, 6, 10), 2))
        .await
        .unwrap();
    assert_eq!(store.created().unwrap().discount_percent, 10);
}

#[tokio::test]
async fn create_booking_without_discounts_stores_none() {
    let store = discount_store();
    service_with(store.clone())
        .create_booking(Uuid::new_v4(), stay(date(2026, 6, 10), 2))
        .await
        .unwrap();
    assert_eq!(store.created().unwrap().discount_percent, 0);
}

#[tokio::test]
async fn create_booking_stops_when_the_discount_cannot_be_worked_out() {
    let store = discount_store();
    let outcome = service_with(store.clone())
        .with_discounts(Arc::new(DiscountsStub(None)))
        .create_booking(Uuid::new_v4(), stay(date(2026, 6, 10), 2))
        .await;
    assert!(outcome.is_err());
    assert_eq!(store.created(), None);
}

struct LinkStub(bool);

#[async_trait]
impl LinkChecker for LinkStub {
    async fn linked_to_ban(&self, _: Uuid) -> anyhow::Result<bool> {
        Ok(self.0)
    }
}

#[tokio::test]
async fn a_guest_linked_to_a_banned_account_is_refused_vaguely_at_approval() {
    let fixture = approval_fixture();
    let outcome = fixture
        .service
        .with_link_check(Arc::new(LinkStub(true)))
        .approve(fixture.detail.host_id, fixture.detail.booking.id)
        .await;
    assert!(matches!(outcome, Err(Error::BookingRefused)));
    assert_eq!(fixture.details.decided_to(), None);
    assert!(fixture.publisher.events().is_empty());
}

#[tokio::test]
async fn an_unlinked_guest_is_approved_as_before() {
    let fixture = approval_fixture();
    fixture
        .service
        .with_link_check(Arc::new(LinkStub(false)))
        .approve(fixture.detail.host_id, fixture.detail.booking.id)
        .await
        .unwrap();
    assert_eq!(fixture.details.decided_to(), Some(Status::Confirmed));
}

type Charge = (Uuid, Uuid, i64, String);

#[derive(Default)]
struct HostFeeStub(Mutex<Vec<Charge>>);

#[async_trait]
impl HostFees for HostFeeStub {
    async fn charge(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
        base_cents: i64,
        currency: &str,
    ) -> anyhow::Result<()> {
        self.0
            .lock()
            .unwrap()
            .push((host_id, booking_id, base_cents, currency.to_owned()));
        Ok(())
    }

    async fn ready(&self, _: Uuid) -> anyhow::Result<bool> {
        Ok(true)
    }
}

struct UnreadyBilling;

#[async_trait]
impl HostFees for UnreadyBilling {
    async fn charge(&self, _: Uuid, _: Uuid, _: i64, _: &str) -> anyhow::Result<()> {
        panic!("a host without working billing must not be charged");
    }

    async fn ready(&self, _: Uuid) -> anyhow::Result<bool> {
        Ok(false)
    }
}

#[tokio::test]
async fn a_host_without_a_card_or_on_billing_hold_cannot_approve() {
    let fixture = approval_fixture();
    let outcome = fixture
        .service
        .with_host_fees(Arc::new(UnreadyBilling))
        .approve(fixture.detail.host_id, fixture.detail.booking.id)
        .await;
    assert!(
        matches!(outcome, Err(Error::HostBillingRequired)),
        "{outcome:?}"
    );
    assert_eq!(fixture.details.decided_to(), None);
    assert!(fixture.publisher.events().is_empty());
}

#[tokio::test]
async fn approve_charges_the_host_fee_on_the_discounted_total() {
    let fixture = approval_fixture();
    fixture.details.change(|state| {
        state.detail.total_cents = 38_000;
        state.detail.currency = "usd".to_owned();
    });
    let fees = Arc::new(HostFeeStub::default());
    fixture
        .service
        .with_host_fees(fees.clone())
        .approve(fixture.detail.host_id, fixture.detail.booking.id)
        .await
        .unwrap();
    assert_eq!(
        *fees.0.lock().unwrap(),
        [(
            fixture.detail.host_id,
            fixture.detail.booking.id,
            38_000,
            "usd".to_owned()
        )]
    );
}

#[tokio::test]
async fn decline_does_not_charge_the_host_fee() {
    let fixture = approval_fixture();
    let fees = Arc::new(HostFeeStub::default());
    fixture
        .service
        .with_host_fees(fees.clone())
        .decline(fixture.detail.host_id, fixture.detail.booking.id, "")
        .await
        .unwrap();
    assert!(fees.0.lock().unwrap().is_empty());
}
