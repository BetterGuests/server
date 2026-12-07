use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use uuid::Uuid;

use super::super::http::query_values;
use super::super::service::options_for;
use super::super::*;
use crate::host_billing::{self, HostFeeReverser};

fn check_in() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 20, 23, 0, 0).unwrap()
}

fn confirmed_booking() -> Booking {
    Booking {
        booking_id: Uuid::new_v4(),
        listing_id: Uuid::new_v4(),
        listing_title: String::new(),
        guest_id: Uuid::new_v4(),
        host_id: Uuid::new_v4(),
        status: STATUS_CONFIRMED.to_owned(),
        starts_on: NaiveDate::from_ymd_opt(2026, 12, 20).unwrap(),
        check_in_time: "16:00".to_owned(),
        time_zone: "America/Phoenix".to_owned(),
        approved_at: None,
        cancellation: None,
        report: None,
    }
}

#[test]
fn either_side_can_cancel_a_confirmed_stay_only_before_check_in() {
    let booking = confirmed_booking();
    for actor in [booking.guest_id, booking.host_id] {
        let before = options_for(&booking, actor, check_in() - TimeDelta::seconds(1)).unwrap();
        assert!(before.can_cancel, "{before:?}");
        let after = options_for(&booking, actor, check_in()).unwrap();
        assert!(!after.can_cancel, "{after:?}");
    }
}

#[test]
fn a_request_cannot_be_cancelled_here() {
    let booking = Booking {
        status: "requested".to_owned(),
        ..confirmed_booking()
    };
    let options =
        options_for(&booking, booking.guest_id, check_in() - TimeDelta::hours(1)).unwrap();
    assert!(!options.can_cancel, "{options:?}");
}

#[test]
fn problems_can_be_reported_for_a_day_after_check_in() {
    let booking = confirmed_booking();
    for (name, now, open) in [
        ("before check-in", check_in() - TimeDelta::seconds(1), false),
        ("at check-in", check_in(), true),
        (
            "last minute",
            check_in() + REPORT_WINDOW - TimeDelta::seconds(1),
            true,
        ),
        ("a day later", check_in() + REPORT_WINDOW, false),
    ] {
        let options = options_for(&booking, booking.guest_id, now).unwrap();
        assert_eq!(options.can_report, open, "{name}: {options:?}");
    }
}

#[derive(Default)]
struct StoreStub {
    booking: Option<Booking>,
    cancelled: Mutex<Vec<Cancellation>>,
    expired: Vec<ExpiredRequest>,
}

#[async_trait]
impl Store for StoreStub {
    async fn booking(&self, _: Uuid, _: Uuid) -> Result<Booking, Error> {
        self.booking.clone().ok_or(Error::BookingNotFound)
    }

    async fn cancel(
        &self,
        _: Uuid,
        cancellation: Cancellation,
        _: DateTime<Utc>,
    ) -> Result<(), Error> {
        self.cancelled.lock().unwrap().push(cancellation);
        Ok(())
    }

    async fn expired_requests(&self, _: i32) -> Result<Vec<ExpiredRequest>, Error> {
        Ok(self.expired.clone())
    }

    async fn expire(&self, _: ExpiredRequest) -> Result<(), Error> {
        Ok(())
    }

    async fn create_report(&self, _: &Report) -> Result<(), Error> {
        unreachable!()
    }

    async fn is_admin(&self, _: Uuid) -> Result<bool, Error> {
        unreachable!()
    }

    async fn team_reports(
        &self,
        _: Uuid,
        _: ReportStatus,
        _: i64,
    ) -> Result<Vec<TeamReport>, Error> {
        unreachable!()
    }

    async fn suspended_booking(&self, _: Uuid, _: Uuid) -> Result<Booking, Error> {
        unreachable!()
    }

    async fn team_cancel(&self, _: Uuid, _: Cancellation, _: &str) -> Result<(), Error> {
        unreachable!()
    }

    async fn resolve(
        &self,
        _: Uuid,
        _: Uuid,
        _: &Decision,
        _: DateTime<Utc>,
    ) -> Result<Report, Error> {
        unreachable!()
    }

    async fn admin_listings(
        &self,
        _: Uuid,
        _: DateTime<Utc>,
        _: i64,
    ) -> Result<Vec<AdminListing>, Error> {
        unreachable!()
    }

    async fn popular_listings(
        &self,
        _: Uuid,
        _: DateTime<Utc>,
        _: &[String],
        _: i64,
    ) -> Result<Vec<PopularListing>, Error> {
        unreachable!()
    }

    async fn pause_listing(&self, _: Uuid, _: Uuid, _: &str) -> Result<Uuid, Error> {
        unreachable!()
    }

    async fn unpause_listing(&self, _: Uuid, _: Uuid, _: DateTime<Utc>) -> Result<Uuid, Error> {
        unreachable!()
    }
}

struct Silent;

impl Publisher for Silent {
    fn publish(&self, _: Uuid, _: &str, _: &Event) {}
}

#[derive(Default)]
struct FeeLog {
    reversed: Mutex<Vec<Uuid>>,
}

#[async_trait]
impl HostFeeReverser for FeeLog {
    async fn reverse(&self, _: Uuid, booking_id: Uuid) -> Result<(), host_billing::Error> {
        self.reversed.lock().unwrap().push(booking_id);
        Ok(())
    }
}

fn service(store: Arc<StoreStub>, now: DateTime<Utc>) -> CancellationService {
    CancellationService::new(store, Arc::new(Silent)).with_clock(Arc::new(move || now))
}

fn holding(booking: &Booking) -> Arc<StoreStub> {
    Arc::new(StoreStub {
        booking: Some(booking.clone()),
        ..StoreStub::default()
    })
}

#[tokio::test]
async fn a_cancellation_is_recorded_and_reverses_the_host_fee() {
    let booking = confirmed_booking();
    let store = holding(&booking);
    let fees = Arc::new(FeeLog::default());
    service(store.clone(), check_in() - TimeDelta::hours(48))
        .with_host_fees(fees.clone())
        .cancel(booking.guest_id, booking.booking_id)
        .await
        .unwrap();
    let cancelled = store.cancelled.lock().unwrap();
    assert_eq!(cancelled.len(), 1);
    assert_eq!(cancelled[0].cancelled_by, CancelledBy::Guest);
    assert_eq!(*fees.reversed.lock().unwrap(), [booking.booking_id]);
}

#[tokio::test]
async fn a_cancellation_after_check_in_is_refused() {
    let booking = confirmed_booking();
    let outcome = service(holding(&booking), check_in() + TimeDelta::hours(1))
        .cancel(booking.guest_id, booking.booking_id)
        .await;
    assert!(matches!(outcome, Err(Error::NotCancellable)), "{outcome:?}");
}

#[tokio::test]
async fn a_host_cancellation_is_recorded_as_by_host() {
    let booking = confirmed_booking();
    let store = holding(&booking);
    service(store.clone(), check_in() - TimeDelta::hours(1))
        .cancel(booking.host_id, booking.booking_id)
        .await
        .unwrap();
    assert_eq!(
        store.cancelled.lock().unwrap()[0].cancelled_by,
        CancelledBy::Host
    );
}

#[tokio::test]
async fn unanswered_requests_expire() {
    let store = Arc::new(StoreStub {
        expired: vec![ExpiredRequest {
            booking_id: Uuid::new_v4(),
            guest_id: Uuid::new_v4(),
        }],
        ..StoreStub::default()
    });
    let expired = service(store, check_in()).expire_requests().await.unwrap();
    assert_eq!(expired, 1);
}

#[test]
fn popular_cities_trim_lowercase_and_drop_repeats() {
    let asked = [
        " Phoenix ".to_owned(),
        "phoenix".to_owned(),
        String::new(),
        "  ".to_owned(),
        "Tempe".to_owned(),
        "a".repeat(MAX_POPULAR_CITY_CHARS + 1),
    ];
    assert_eq!(popular_cities(&asked), ["phoenix", "tempe"]);
}

#[test]
fn popular_cities_stop_at_the_cap() {
    let many: Vec<String> = (0..MAX_POPULAR_CITIES + 5)
        .map(|_| Uuid::new_v4().to_string())
        .collect();
    assert_eq!(popular_cities(&many).len(), MAX_POPULAR_CITIES);
}

#[test]
fn query_values_drop_what_cannot_be_read() {
    let query = "city=San+Jos%C3%A9&city=%zz&city=a;b&other=x&city=Tempe";
    assert_eq!(query_values(Some(query), "city"), ["San José", "Tempe"]);
    assert!(query_values(None, "city").is_empty());
}
