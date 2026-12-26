use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::NaiveDate;
use uuid::Uuid;

use crate::bookings::{self, Booking, BookingReader, Detail, Role, Status};
use crate::direct_checkout::{self, CheckoutQuote, Stay};
use crate::payment_links::{Error, LinkSource, LiveCheckout, Service, Store};

const PASTED: &str = "https://stay.example.com/p?in=2026-01-03&out=2026-01-05";
const LIVE: &str = "https://booking.hospitable.com/book/site/1/quote-1";

struct StoreStub(Option<&'static str>);

#[async_trait]
impl Store for StoreStub {
    async fn find(&self, _: Uuid, _: Uuid) -> Result<Option<String>, Error> {
        Ok(self.0.map(str::to_owned))
    }
    async fn save(&self, _: Uuid, _: Uuid, _: &str) -> Result<(), Error> {
        Ok(())
    }
    async fn remove(&self, _: Uuid, _: Uuid) -> Result<(), Error> {
        Ok(())
    }
    async fn for_booking(&self, _: Uuid, _: Uuid) -> Result<Option<String>, Error> {
        Ok(self.0.map(str::to_owned))
    }
}

struct BookingsStub(Status, Role);

#[async_trait]
impl BookingReader for BookingsStub {
    async fn get(&self, guest_id: Uuid, id: Uuid) -> Result<Detail, bookings::Error> {
        Ok(Detail {
            booking: Booking {
                id,
                guest_id,
                status: self.0,
                starts_on: NaiveDate::from_ymd_opt(2027, 3, 5).unwrap(),
                ends_on: NaiveDate::from_ymd_opt(2027, 3, 9).unwrap(),
                ..Booking::default()
            },
            role: self.1,
            ..Detail::default()
        })
    }
    async fn list_for_guest(&self, _: Uuid) -> Result<Vec<Detail>, bookings::Error> {
        Ok(Vec::new())
    }
    async fn list_for_host(&self, _: Uuid) -> Result<Vec<Detail>, bookings::Error> {
        Ok(Vec::new())
    }
    async fn list_requests_for_host(&self, _: Uuid) -> Result<Vec<Detail>, bookings::Error> {
        Ok(Vec::new())
    }
}

#[derive(Default)]
struct LiveStub {
    offered: bool,
    asked: Mutex<Vec<Stay>>,
}

#[async_trait]
impl LiveCheckout for LiveStub {
    async fn offered(&self, _: Uuid) -> anyhow::Result<bool> {
        Ok(self.offered)
    }
    async fn booked_quote(
        &self,
        _: Uuid,
        _: Uuid,
        stay: Stay,
    ) -> Result<CheckoutQuote, direct_checkout::Error> {
        self.asked.lock().unwrap().push(stay);
        Ok(CheckoutQuote {
            quote_id: "quote-1".to_owned(),
            booking_url: LIVE.to_owned(),
            currency: "USD".to_owned(),
            lines: Vec::new(),
            total_cents: 50_000,
        })
    }
}

fn service(saved: Option<&'static str>, status: Status, role: Role) -> Service {
    Service::new(
        Arc::new(StoreStub(saved)),
        Arc::new(BookingsStub(status, role)),
    )
}

async fn open(service: &Service) -> Result<crate::payment_links::BookingLink, Error> {
    service
        .for_booking(Uuid::new_v4(), Uuid::new_v4(), None)
        .await
}

#[tokio::test]
async fn a_saved_link_opens_with_the_booked_dates_and_wins_over_the_live_one() {
    let live = Arc::new(LiveStub {
        offered: true,
        ..LiveStub::default()
    });
    let service =
        service(Some(PASTED), Status::Confirmed, Role::Guest).with_live_checkout(live.clone());
    let link = open(&service).await.unwrap();
    assert_eq!(
        link.url,
        "https://stay.example.com/p?in=2027-03-05&out=2027-03-09"
    );
    assert_eq!(link.source, LinkSource::Host);
    assert!(live.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_linked_place_gets_a_live_checkout_for_the_booked_dates() {
    let live = Arc::new(LiveStub {
        offered: true,
        ..LiveStub::default()
    });
    let service = service(None, Status::Confirmed, Role::Guest).with_live_checkout(live.clone());
    let link = open(&service).await.unwrap();
    assert_eq!(link.url, LIVE);
    assert_eq!(link.total_cents, Some(50_000));
    let asked = live.asked.lock().unwrap();
    assert_eq!(asked[0].starts_on.to_string(), "2027-03-05");
    assert_eq!(asked[0].ends_on.to_string(), "2027-03-09");
}

#[tokio::test]
async fn nobody_pays_before_the_host_confirms_or_for_someone_elses_trip() {
    for status in [
        Status::Requested,
        Status::Declined,
        Status::Cancelled,
        Status::Completed,
    ] {
        let refused = open(&service(Some(PASTED), status, Role::Guest)).await;
        assert!(matches!(refused, Err(Error::NotConfirmed)), "{status:?}");
    }
    let host = open(&service(Some(PASTED), Status::Confirmed, Role::Host)).await;
    assert!(matches!(host, Err(Error::BookingNotFound)));
}

#[tokio::test]
async fn a_place_without_any_link_says_so() {
    let unlinked = service(None, Status::Confirmed, Role::Guest)
        .with_live_checkout(Arc::new(LiveStub::default()));
    assert!(matches!(open(&unlinked).await, Err(Error::NoLink)));
    let off = service(None, Status::Confirmed, Role::Guest);
    assert!(matches!(open(&off).await, Err(Error::NoLink)));
}
