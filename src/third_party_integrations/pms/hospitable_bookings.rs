use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Days, NaiveDate, NaiveTime, Utc};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::Value;
use tokio::time::Instant;
use uuid::Uuid;

use super::client::{
    FlexibleId, FlexibleNumber, Payload, asking_for_json, decode_payload, detail_address, failed,
    read_limited, send_waiting_out_short_limits, within,
};
use super::hospitable_calendar::answer_for_logs;
use super::text::form_encode;
use super::{Error, GuestDetails, HospitableSource, HostTokens, PropertyLinks, ProviderName};

const READ_DEADLINE: Duration = Duration::from_secs(30);
const PAGE_SIZE: usize = 100;
const MOST_PAGES: usize = 10;
const LOOK_NEAR_ARRIVAL: Days = Days::new(14);
const INCLUDES: &str = "guest,financials";
const MADE_ON_THE_HOSTS_SITE: [&str; 2] = ["direct", "manual"];
const CURRENCY: &str = "USD";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteReservationStatus {
    Accepted,
    Cancelled,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteReservation {
    pub id: String,
    pub on_the_hosts_site: bool,
    pub status: SiteReservationStatus,
    pub check_in: NaiveDate,
    pub check_out: NaiveDate,
    pub guest: Option<GuestDetails>,
    pub total_cents: Option<i64>,
    pub cleaning_cents: Option<i64>,
    pub fees_listed: bool,
    pub confirmation_code: Option<String>,
    pub booked_at: Option<DateTime<Utc>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Line {
    label: String,
    amount: Option<FlexibleNumber>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct GuestMoney {
    fees: Vec<Line>,
    total_price: Line,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct HostMoney {
    guest_fees: Vec<Line>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Financials {
    guest: GuestMoney,
    host: HostMoney,
    currency: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StatusNow {
    category: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Status {
    current: StatusNow,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ReplyGuest {
    first_name: String,
    last_name: String,
    email: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Reply {
    id: String,
    platform: String,
    platform_id: FlexibleId,
    booking_date: String,
    arrival_date: String,
    departure_date: String,
    reservation_status: Status,
    stay_type: String,
    guest: Option<ReplyGuest>,
    financials: Option<Financials>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Page {
    data: Vec<Value>,
}

impl Payload for Page {}

#[derive(Default, Deserialize)]
#[serde(default)]
struct One {
    data: Reply,
}

impl Payload for One {}

fn day(text: &str) -> Result<NaiveDate, Error> {
    text.get(..10)
        .and_then(|day| day.parse().ok())
        .ok_or_else(|| failed("a booking without its dates"))
}

fn moment(text: &str) -> Option<DateTime<Utc>> {
    let whole = DateTime::parse_from_rfc3339(text).map(|moment| moment.with_timezone(&Utc));
    whole.ok().or_else(|| {
        let day: NaiveDate = text.parse().ok()?;
        Some(day.and_time(NaiveTime::MIN).and_utc())
    })
}

fn cents(line: &Line) -> Option<i64> {
    line.amount
        .map(|amount| amount.0)
        .filter(|cents| cents.is_finite())
        .map(|cents| cents.round() as i64)
}

fn cleaning_in(lines: &[Line]) -> Option<i64> {
    let cleaning: Vec<&Line> = lines
        .iter()
        .filter(|line| line.label.to_lowercase().contains("clean"))
        .collect();
    if cleaning.is_empty() {
        return None;
    }
    cleaning
        .into_iter()
        .map(|line| cents(line).map(i64::abs))
        .sum()
}

impl Reply {
    fn reservation(self) -> Result<SiteReservation, Error> {
        if self.id.is_empty() {
            return Err(failed("a booking without an id"));
        }
        let money = self
            .financials
            .filter(|money| money.currency.trim().eq_ignore_ascii_case(CURRENCY))
            .unwrap_or_default();
        let cleaning_cents =
            cleaning_in(&money.guest.fees).or_else(|| cleaning_in(&money.host.guest_fees));
        let names_cleaning = [&money.guest.fees, &money.host.guest_fees]
            .into_iter()
            .flatten()
            .any(|line| line.label.to_lowercase().contains("clean"));
        Ok(SiteReservation {
            on_the_hosts_site: MADE_ON_THE_HOSTS_SITE.contains(&self.platform.as_str())
                && self.stay_type != "owner_stay",
            status: match self.reservation_status.current.category.as_str() {
                "accepted" => SiteReservationStatus::Accepted,
                "cancelled" | "not accepted" | "not_accepted" => SiteReservationStatus::Cancelled,
                _ => SiteReservationStatus::Other,
            },
            check_in: day(&self.arrival_date)?,
            check_out: day(&self.departure_date)?,
            guest: self.guest.map(|guest| GuestDetails {
                first_name: guest.first_name,
                last_name: guest.last_name,
                email: guest.email,
                phone: String::new(),
            }),
            total_cents: cents(&money.guest.total_price).filter(|cents| *cents > 0),
            cleaning_cents,
            fees_listed: !names_cleaning && !money.guest.fees.is_empty(),
            confirmation_code: Some(self.platform_id.0.trim().to_owned())
                .filter(|code| (1..=255).contains(&code.chars().count())),
            booked_at: moment(&self.booking_date),
            id: self.id,
        })
    }
}

fn arriving(property_id: &str, first: NaiveDate, last: NaiveDate) -> [(&str, String); 6] {
    [
        ("properties[]", property_id.to_owned()),
        ("start_date", first.to_string()),
        ("end_date", last.to_string()),
        ("date_query", "checkin".to_owned()),
        ("include", INCLUDES.to_owned()),
        ("per_page", PAGE_SIZE.to_string()),
    ]
}

fn encoded(query: &[(&str, String)]) -> String {
    let pairs: Vec<(&str, &str)> = query
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    form_encode(&pairs)
}

impl HospitableSource {
    async fn read_bookings(
        &self,
        access_token: &str,
        address: &str,
        deadline: Instant,
    ) -> Result<(StatusCode, Vec<u8>), Error> {
        let request = asking_for_json(self.client.get(address).bearer_auth(access_token))?;
        within(deadline, async {
            let response = send_waiting_out_short_limits(&self.client, request).await?;
            let status = response.status();
            Ok((status, read_limited(response).await?))
        })
        .await
    }

    pub async fn raw_reservations(
        &self,
        access_token: &str,
        property_id: &str,
        arrival: NaiveDate,
        code: &str,
        deadline: Instant,
    ) -> Result<(u16, Value), Error> {
        let mut query = arriving(property_id, arrival, arrival).to_vec();
        query.push(("platform_id", code.to_owned()));
        let address = format!("{}/v2/reservations?{}", self.address, encoded(&query));
        let (status, body) = self.read_bookings(access_token, &address, deadline).await?;
        let reply = serde_json::from_slice(&body).unwrap_or(Value::Null);
        Ok((status.as_u16(), reply))
    }
}

pub struct HospitableBookings {
    source: Arc<HospitableSource>,
    tokens: Arc<dyn HostTokens>,
    links: Arc<dyn PropertyLinks>,
}

impl HospitableBookings {
    pub fn new(
        source: Arc<HospitableSource>,
        tokens: Arc<dyn HostTokens>,
        links: Arc<dyn PropertyLinks>,
    ) -> Self {
        Self {
            source,
            tokens,
            links,
        }
    }

    pub async fn property_of(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Option<String>, Error> {
        let linked = self.links.property_for(listing_id).await?;
        Ok(linked
            .filter(|linked| {
                linked.host_id == host_id && linked.provider == ProviderName::HOSPITABLE
            })
            .map(|linked| linked.property_id))
    }

    pub(super) fn address(&self) -> &str {
        &self.source.address
    }

    pub(super) async fn read<T: Payload>(
        &self,
        host_id: Uuid,
        address: &str,
    ) -> Result<Option<T>, Error> {
        let deadline = Instant::now() + READ_DEADLINE;
        let provider = ProviderName::HOSPITABLE;
        let token = self
            .tokens
            .access_token(host_id, &provider, deadline)
            .await?;
        let mut reply = self.source.read_bookings(&token, address, deadline).await?;
        if reply.0 == StatusCode::UNAUTHORIZED {
            let renewed = self
                .tokens
                .renew(host_id, &provider, &token, deadline)
                .await?;
            reply = self
                .source
                .read_bookings(&renewed, address, deadline)
                .await?;
        }
        let (status, body) = reply;
        if status != StatusCode::OK && status != StatusCode::NOT_FOUND {
            tracing::warn!(
                host = %host_id,
                status = status.as_u16(),
                answer = answer_for_logs(&body, &GuestDetails::default()),
                "Hospitable refused a read"
            );
        }
        match status {
            StatusCode::OK => decode_payload(&body)
                .map(Some)
                .ok_or_else(|| failed("decode: unexpected response")),
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Error::CredentialsRefused),
            StatusCode::TOO_MANY_REQUESTS => Err(Error::ProviderBusy),
            status => Err(failed(format!("status {}", status.as_u16()))),
        }
    }

    pub async fn near(
        &self,
        host_id: Uuid,
        property_id: &str,
        arrival: NaiveDate,
    ) -> Result<Vec<SiteReservation>, Error> {
        let (first, last) = (arrival - LOOK_NEAR_ARRIVAL, arrival + LOOK_NEAR_ARRIVAL);
        let mut found = Vec::new();
        for page in 1..=MOST_PAGES {
            let mut query = arriving(property_id, first, last).to_vec();
            query.push(("status[]", "accepted".to_owned()));
            query.push(("page", page.to_string()));
            let address = format!(
                "{}/v2/reservations?{}",
                self.source.address,
                encoded(&query)
            );
            let there: Page = self
                .read(host_id, &address)
                .await?
                .ok_or_else(|| failed("status 404"))?;
            let received = there.data.len();
            for reply in there.data {
                let read = serde_json::from_value::<Reply>(reply)
                    .map_err(failed)
                    .and_then(Reply::reservation);
                match read {
                    Ok(reservation) => found.push(reservation),
                    Err(error) => {
                        tracing::warn!(%error, property_id, "Skip an unreadable Hospitable booking");
                    }
                }
            }
            if received < PAGE_SIZE {
                return Ok(found);
            }
        }
        Err(failed("the list of bookings did not end"))
    }

    pub async fn reservation(
        &self,
        host_id: Uuid,
        id: &str,
    ) -> Result<Option<SiteReservation>, Error> {
        let query = encoded(&[("include", INCLUDES.to_owned())]);
        let address = detail_address(
            &self.source.address,
            "/v2/reservations/",
            id,
            &format!("?{query}"),
        )
        .ok_or_else(|| failed("unusable booking id"))?;
        let there: Option<One> = self.read(host_id, &address).await?;
        there.map(|one| one.data.reservation()).transpose()
    }
}
