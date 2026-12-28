use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Days, NaiveDate, TimeZone, Utc};
use uuid::Uuid;

use super::super::*;

#[derive(Default)]
pub struct StoreStub {
    pub created: Mutex<Option<Booking>>,
    pub fails_create: Option<fn() -> Error>,
    pub fails_rules: Option<fn() -> Error>,
    pub time_zone: &'static str,
    pub minimum_nights: i64,
    pub open_requests: i64,
    pub awaits_calendar: bool,
}

impl StoreStub {
    pub fn created(&self) -> Option<Booking> {
        self.created.lock().unwrap().clone()
    }
}

#[async_trait]
impl BookingStore for StoreStub {
    async fn listing_rules(&self, _: Uuid, _: Uuid, _: NaiveDate) -> Result<ListingRules, Error> {
        if let Some(fails) = self.fails_rules {
            return Err(fails());
        }
        Ok(ListingRules {
            time_zone: self.time_zone.to_owned(),
            minimum_nights: self.minimum_nights,
            open_requests: self.open_requests,
            host_billing_hold: false,
            awaits_calendar: self.awaits_calendar,
        })
    }

    async fn create(&self, _: Uuid, booking: &Booking) -> Result<(), Error> {
        *self.created.lock().unwrap() = Some(booking.clone());
        self.fails_create.map_or(Ok(()), |fails| Err(fails()))
    }
}

#[derive(Default)]
pub struct DetailState {
    pub detail: Detail,
    pub decide_fails: Option<fn() -> Error>,
    pub get_fails: Option<fn() -> Error>,
    pub decided_to: Option<Status>,
    pub decided_reason: String,
    pub cancelled: bool,
    pub guest_list: Vec<Detail>,
    pub host_list: Vec<Detail>,
    pub overlapping: Vec<Detail>,
}

#[derive(Default)]
pub struct DetailStub(pub Mutex<DetailState>);

impl DetailStub {
    pub fn holding(state: DetailState) -> Arc<Self> {
        Arc::new(Self(Mutex::new(state)))
    }

    pub fn change(&self, change: impl FnOnce(&mut DetailState)) {
        change(&mut self.0.lock().unwrap());
    }

    pub fn decided_to(&self) -> Option<Status> {
        self.0.lock().unwrap().decided_to
    }
}

#[async_trait]
impl DetailStore for DetailStub {
    async fn get(&self, _: Uuid, _: Uuid) -> Result<Detail, Error> {
        let state = self.0.lock().unwrap();
        match state.get_fails {
            Some(fails) => Err(fails()),
            None => Ok(state.detail.clone()),
        }
    }

    async fn list_for_guest(&self, _: Uuid) -> Result<Vec<Detail>, Error> {
        Ok(self.0.lock().unwrap().guest_list.clone())
    }

    async fn list_for_host(&self, _: Uuid) -> Result<Vec<Detail>, Error> {
        Ok(self.0.lock().unwrap().host_list.clone())
    }

    async fn list_requests_for_host(&self, _: Uuid) -> Result<Vec<Detail>, Error> {
        Ok(self.0.lock().unwrap().host_list.clone())
    }

    async fn decide(
        &self,
        _: Uuid,
        _: Uuid,
        next: Status,
        reason: &str,
        _: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut state = self.0.lock().unwrap();
        if let Some(fails) = state.decide_fails {
            return Err(fails());
        }
        state.decided_reason = reason.to_owned();
        state.decided_to = Some(next);
        state.detail.booking.status = next;
        Ok(())
    }

    async fn cancel_by_guest(&self, _: Uuid, _: Uuid) -> Result<(), Error> {
        let mut state = self.0.lock().unwrap();
        state.cancelled = true;
        state.detail.booking.status = Status::Cancelled;
        Ok(())
    }

    async fn list_overlapping(
        &self,
        _: Uuid,
        _: NaiveDate,
        _: NaiveDate,
    ) -> Result<Vec<Detail>, Error> {
        Ok(self.0.lock().unwrap().overlapping.clone())
    }
}

#[derive(Default)]
pub struct PublisherStub(pub Mutex<Vec<(Uuid, String, BookingEvent)>>);

impl PublisherStub {
    pub fn events(&self) -> Vec<(Uuid, String, BookingEvent)> {
        self.0.lock().unwrap().clone()
    }
}

impl Publisher for PublisherStub {
    fn publish(&self, user_id: Uuid, kind: &str, event: &BookingEvent) {
        self.0
            .lock()
            .unwrap()
            .push((user_id, kind.to_owned(), *event));
    }
}

pub struct VerificationStub(pub Option<Option<Uuid>>);

#[async_trait]
impl VerificationChecker for VerificationStub {
    async fn current_verification_id(&self, _: Uuid) -> anyhow::Result<Option<Uuid>> {
        self.0.ok_or_else(|| anyhow::anyhow!("boom"))
    }
}

pub fn at(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
) -> impl Fn() -> DateTime<Utc> + Send + Sync + 'static {
    let moment = Utc
        .with_ymd_and_hms(year, month, day, hour, minute, 0)
        .unwrap();
    move || moment
}

pub fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

pub fn later(from: NaiveDate, days: u64) -> NaiveDate {
    from.checked_add_days(Days::new(days)).unwrap()
}

pub fn today() -> NaiveDate {
    Utc::now().date_naive()
}

pub fn service_with(store: Arc<StoreStub>) -> BookingService {
    let mut service = BookingService::new(store);
    service.now = Arc::new(at(2026, 6, 1, 0, 0));
    service.new_id = Arc::new(Uuid::nil);
    service
}

pub fn stay(starts_on: NaiveDate, nights: u64) -> CreateBookingInput {
    CreateBookingInput {
        listing_id: Uuid::new_v4(),
        starts_on,
        ends_on: later(starts_on, nights),
        expected_total_cents: None,
        can_take_payment: false,
    }
}

pub struct ApprovalFixture {
    pub service: BookingService,
    pub details: Arc<DetailStub>,
    pub publisher: Arc<PublisherStub>,
    pub detail: Detail,
}

pub fn approval_fixture() -> ApprovalFixture {
    let detail = Detail {
        booking: Booking {
            id: Uuid::new_v4(),
            guest_id: Uuid::new_v4(),
            status: Status::Requested,
            starts_on: later(today(), 7),
            ..Booking::default()
        },
        host_id: Uuid::new_v4(),
        role: Role::Host,
        ..Detail::default()
    };
    let details = DetailStub::holding(DetailState {
        detail: detail.clone(),
        ..DetailState::default()
    });
    let publisher = Arc::new(PublisherStub::default());
    let service = service_with(Arc::default())
        .with_details(details.clone())
        .with_publisher(publisher.clone());
    ApprovalFixture {
        service,
        details,
        publisher,
        detail,
    }
}
