mod booking_link;
mod database;
mod host_calendar;
mod http;
mod service;
mod stay_link;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::to_bytes;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use serde_json::{Value, json};
use tokio::time::Instant;
use uuid::Uuid;

use super::*;
use crate::third_party_integrations::pms::{
    self, GuestDetails, Guests, HospitableSource, HostTokens, KeptTokens, Link, LinkedProperty,
    PropertyLinks, ProviderName, SealedTokens, SignInVault,
};

const PROPERTY: &str = "c8c9f4d0-adf7-4562-8672-29f047a02b8b";
const BOOKING_URL: &str = "https://booking.hospitable.com/book/sea-site/123/quote-1";

#[derive(Clone, Default)]
struct Seen {
    path: String,
    authorization: String,
    body: Value,
}

type Log = Arc<Mutex<Vec<Seen>>>;

async fn serve(
    answer: impl Fn(&Seen) -> Response + Clone + Send + Sync + 'static,
) -> (String, Log) {
    let log = Log::default();
    let recorded = log.clone();
    let router = Router::new().fallback(move |request: Request| {
        let recorded = recorded.clone();
        let answer = answer.clone();
        async move {
            let (parts, body) = request.into_parts();
            let body = to_bytes(body, 1 << 20).await.unwrap_or_default();
            let seen = Seen {
                path: parts.uri.path().to_owned(),
                authorization: parts
                    .headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_owned(),
                body: serde_json::from_slice(&body).unwrap_or_default(),
            };
            let response = answer(&seen);
            recorded.lock().unwrap().push(seen);
            response
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, log)
}

fn real_reply() -> Value {
    json!({
        "data": {
            "quote_id": "quote-1",
            "booking_url": BOOKING_URL,
            "currency": "USD",
            "financials": {
                "taxes": [
                    {"amount": 11262, "formatted": "$112.62", "label": "State lodging tax", "category": "Taxes"},
                    {"amount": 3072, "formatted": "$30.72", "label": "County lodging tax", "category": "Taxes"},
                    {"amount": 4096, "formatted": "$40.96", "label": "State sales tax", "category": "Taxes"},
                    {"amount": 512, "formatted": "$5.12", "label": "County sales tax", "category": "Taxes"}
                ],
                "fees": [
                    {"amount": 23000, "formatted": "$230.00", "label": "Cleaning fee", "category": "Guest fees"},
                    {"amount": 0, "formatted": "$0.00", "label": "Service fee", "category": "Guest fees"}
                ],
                "discounts": [],
                "totals": {
                    "sub_total": {"amount": 79380, "formatted": "$793.80", "label": "Sub Total", "category": "Subtotal"},
                    "total_fees": {"amount": 23000, "formatted": "$230.00", "label": "Total Fees", "category": "Guest total price"},
                    "total": {"amount": 121322, "formatted": "$1,213.22", "label": "Total Price", "category": "Guest total price"},
                    "total_without_taxes": {"amount": 102380, "formatted": "$1,023.80", "label": "Total without taxes", "category": "Guest total price"}
                }
            }
        }
    })
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, body.to_string()).into_response()
}

fn date(month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2027, month, day).unwrap()
}

fn new_year() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap()
}

fn guests(adults: i64) -> Guests {
    Guests {
        adults,
        children: 0,
        infants: 0,
        pets: 0,
    }
}

fn maria() -> GuestDetails {
    GuestDetails {
        first_name: "Maria".to_owned(),
        last_name: "Santos".to_owned(),
        email: "maria@example.test".to_owned(),
        phone: "+15551234567".to_owned(),
    }
}

#[derive(Default)]
struct LinksStub(HashMap<Uuid, LinkedProperty>);

#[async_trait]
impl PropertyLinks for LinksStub {
    async fn link(&self, _: Uuid, _: &ProviderName, _: &[Link]) -> Result<(), pms::Error> {
        Ok(())
    }

    async fn relink(&self, _: Uuid, _: &ProviderName, _: &[Link]) -> Result<(), pms::Error> {
        Ok(())
    }

    async fn linked(&self, _: Uuid, _: &ProviderName) -> Result<Vec<Link>, pms::Error> {
        Ok(Vec::new())
    }

    async fn property_for(&self, listing_id: Uuid) -> Result<Option<LinkedProperty>, pms::Error> {
        Ok(self.0.get(&listing_id).cloned())
    }
}

struct ListingsStub {
    row: Option<CheckoutListing>,
    dates_taken: bool,
    visits: Visits,
}

type Visits = Arc<Mutex<Vec<(Uuid, Stay, Option<i64>, Option<String>)>>>;

#[async_trait]
impl Listings for ListingsStub {
    async fn listing(&self, _: Uuid, _: Uuid) -> Result<Option<CheckoutListing>, Error> {
        Ok(self.row.clone())
    }

    async fn dates_taken(&self, _: Uuid, _: NaiveDate, _: NaiveDate) -> Result<bool, Error> {
        Ok(self.dates_taken)
    }

    async fn record_visit(
        &self,
        guest_id: Uuid,
        stay: &Stay,
        quoted_cleaning_cents: Option<i64>,
        sent_email: Option<&str>,
    ) -> Result<(), Error> {
        self.visits.lock().unwrap().push((
            guest_id,
            *stay,
            quoted_cleaning_cents,
            sent_email.map(str::to_owned),
        ));
        Ok(())
    }
}

#[derive(Default)]
struct ScreeningStub {
    refusal: Option<fn() -> bookings::Error>,
    screened: Mutex<Vec<(Uuid, Uuid, NaiveDate, NaiveDate)>>,
}

impl ScreeningStub {
    fn refusing(refusal: fn() -> bookings::Error) -> Self {
        Self {
            refusal: Some(refusal),
            ..Self::default()
        }
    }

    fn screened(&self) -> usize {
        self.screened.lock().unwrap().len()
    }
}

#[async_trait]
impl GuestScreening for ScreeningStub {
    async fn screen(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<(), bookings::Error> {
        self.screened
            .lock()
            .unwrap()
            .push((guest_id, listing_id, starts_on, ends_on));
        self.refusal.map_or(Ok(()), |refusal| Err(refusal()))
    }
}

struct ContactsStub(Option<GuestDetails>);

#[async_trait]
impl GuestContacts for ContactsStub {
    async fn contact(&self, _: Uuid) -> anyhow::Result<GuestDetails> {
        self.0
            .clone()
            .ok_or_else(|| anyhow::anyhow!("clerk is down"))
    }
}

struct TokensStub {
    kept: Option<&'static str>,
    renewed: &'static str,
    renewals: Mutex<Vec<String>>,
}

impl TokensStub {
    fn holding(kept: &'static str, renewed: &'static str) -> Self {
        Self {
            kept: Some(kept),
            renewed,
            renewals: Mutex::default(),
        }
    }
}

#[async_trait]
impl HostTokens for TokensStub {
    async fn access_token(
        &self,
        _: Uuid,
        _: &ProviderName,
        _: Instant,
    ) -> Result<String, pms::Error> {
        self.kept
            .map(str::to_owned)
            .ok_or(pms::Error::SignInExpired)
    }

    async fn renew(
        &self,
        _: Uuid,
        _: &ProviderName,
        refused_token: &str,
        _: Instant,
    ) -> Result<String, pms::Error> {
        self.renewals.lock().unwrap().push(refused_token.to_owned());
        Ok(self.renewed.to_owned())
    }
}

#[derive(Default)]
struct MemoryVault(Mutex<HashMap<(Uuid, ProviderName), KeptTokens>>);

#[async_trait]
impl SignInVault for MemoryVault {
    async fn keep(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        tokens: &SealedTokens,
    ) -> Result<(), pms::Error> {
        self.0.lock().unwrap().insert(
            (host_id, provider.clone()),
            KeptTokens {
                tokens: tokens.clone(),
                generation: 1,
            },
        );
        Ok(())
    }

    async fn kept(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
    ) -> Result<Option<KeptTokens>, pms::Error> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(&(host_id, provider.clone()))
            .cloned())
    }

    async fn replace(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        generation: i64,
        tokens: &SealedTokens,
    ) -> Result<bool, pms::Error> {
        let mut rows = self.0.lock().unwrap();
        let Some(kept) = rows.get_mut(&(host_id, provider.clone())) else {
            return Ok(false);
        };
        if kept.generation != generation {
            return Ok(false);
        }
        *kept = KeptTokens {
            tokens: tokens.clone(),
            generation: generation + 1,
        };
        Ok(true)
    }

    async fn forget(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        _: i64,
    ) -> Result<(), pms::Error> {
        self.0.lock().unwrap().remove(&(host_id, provider.clone()));
        Ok(())
    }
}

struct World {
    host: Uuid,
    guest: Uuid,
    listing: Uuid,
    links: LinksStub,
    listing_row: Option<CheckoutListing>,
    visits: Visits,
    dates_taken: bool,
    screening: Arc<ScreeningStub>,
    contacts: Option<GuestDetails>,
    now: DateTime<Utc>,
}

impl World {
    fn new() -> Self {
        let host = Uuid::new_v4();
        let listing = Uuid::new_v4();
        let mut links = LinksStub::default();
        links.0.insert(
            listing,
            LinkedProperty {
                host_id: host,
                provider: ProviderName::HOSPITABLE,
                property_id: PROPERTY.to_owned(),
            },
        );
        Self {
            host,
            guest: Uuid::new_v4(),
            listing,
            links,
            listing_row: Some(CheckoutListing {
                host_id: host,
                time_zone: "America/Los_Angeles".to_owned(),
                open_for_booking: true,
                awaits_calendar: false,
                booking_url: None,
            }),
            dates_taken: false,
            visits: Visits::default(),
            screening: Arc::default(),
            contacts: Some(maria()),
            now: new_year(),
        }
    }

    fn stay(&self) -> Stay {
        Stay {
            listing_id: self.listing,
            starts_on: date(1, 10),
            ends_on: date(1, 13),
            guests: guests(2),
        }
    }

    fn service(self, tokens: Arc<dyn HostTokens>, hospitable: &str) -> CheckoutService {
        let now = self.now;
        CheckoutService::new(
            Arc::new(self.links),
            tokens,
            Arc::new(HospitableSource::new("client", "secret").with_base_url(hospitable)),
            Arc::new(ListingsStub {
                row: self.listing_row,
                dates_taken: self.dates_taken,
                visits: self.visits,
            }),
            self.screening,
        )
        .with_contacts(Arc::new(ContactsStub(self.contacts)))
        .with_clock(Arc::new(move || now))
    }
}
