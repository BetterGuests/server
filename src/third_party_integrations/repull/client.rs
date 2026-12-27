use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use chrono::{DateTime, Days, NaiveDate, Utc};
use reqwest::{RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{ApiKey, Error, Settings};
use crate::listings::Address;
use crate::third_party_integrations::pms;
use crate::third_party_integrations::pms::client::{
    FlexibleId, FlexibleNumber, Payload, new_api_client, send_json, with_json,
};

pub(super) const DOLLARS: &str = "USD";
const LOOK_AROUND_CHECK_IN: Days = Days::new(2);
const LOOK_NEAR_CHECK_IN: Days = Days::new(14);
const CALL_DEADLINE: Duration = Duration::from_secs(15);
const PLACES_PER_PAGE: &str = "100";
const MOST_PAGES: usize = 20;
const LARGEST_PRICE: f64 = 10_000_000.0;
const LONGEST_CODE: usize = 64;
const HIDDEN: &str = "[hidden]";
const DATES_TAKEN_CODES: [&str; 3] = [
    "pms_unavailable",
    "reservation_dates_taken",
    "dates_not_available",
];
const SURELY_MADE_CODES: [&str; 2] = ["pms_duplicate", "reservation_created_in_pms_only"];
const KEY_IN_USE_CODE: &str = "idempotency_key_in_use";
const INVALID_CREDENTIALS_CODE: &str = "invalid_credentials";
const RECONNECT_NEEDED_CODE: &str = "connection_reauth_required";
const ALREADY_IMPORTING_STATUS: u16 = 409;
const HOSPITABLE: &str = "hospitable";
const CONNECTED: &str = "pms";
const HELD_BY_REPULL: &str = "repull";
const RESERVATIONS_PER_PAGE: &str = "100";
const LISTINGS_STAGE: &str = "listings";
const PLACE_SHEET_PARTS: &str = "content,details,photos,pricing";
const LONGEST_BOOKING_NUMBER: usize = 255;
const NOTE_WE_TAKE_PAYMENT: &str =
    "Better Guests takes the guest's payment. Please do not charge the guest.";
const NOTE_GUEST_PAYS_HOST: &str =
    "The guest pays you directly. Better Guests has not charged the guest.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPlace {
    pub name: String,
    pub street: String,
    pub city: String,
    pub state: String,
    pub postal_code: String,
    pub country_code: String,
    pub nightly_cents: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub id: i64,
    pub name: String,
    pub active: bool,
    pub currency: String,
    pub channels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Night {
    pub date: NaiveDate,
    pub available: bool,
    pub price_cents: Option<i64>,
    pub minimum_nights: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NightChange {
    pub available: Option<bool>,
    pub price_cents: Option<i64>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Guest {
    pub first_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
}

impl std::fmt::Debug for Guest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Guest([hidden])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewReservation {
    pub place_id: i64,
    pub connected: bool,
    pub check_in: NaiveDate,
    pub check_out: NaiveDate,
    pub guest: Guest,
    pub our_code: String,
    pub pays_here: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReservationStatus {
    Confirmed,
    Pending,
    Cancelled,
    Completed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reservation {
    pub id: i64,
    pub place_id: i64,
    pub check_in: NaiveDate,
    pub check_out: NaiveDate,
    pub status: ReservationStatus,
    pub source: String,
    pub guest: Option<Guest>,
    pub total_cents: Option<i64>,
    pub cleaning_cents: Option<i64>,
    pub fees_listed: bool,
    pub confirmation_code: Option<String>,
    pub pms_reservation_id: Option<String>,
    pub booked_at: Option<DateTime<Utc>>,
    pub first_seen_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub provider: String,
    pub id: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct HospitableConnection {
    pub connection_id: String,
    pub webhook_url: Option<String>,
}

impl std::fmt::Debug for HospitableConnection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("HospitableConnection([hidden])")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ConnectionRecord {
    pub record_id: String,
    pub handle: String,
    pub provider: String,
    pub created_at: Option<DateTime<Utc>>,
    pub webhook_url: Option<String>,
}

impl std::fmt::Debug for ConnectionRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConnectionRecord")
            .field("handle", &self.handle)
            .field("created_at", &self.created_at)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportStart {
    Started,
    AlreadyImported,
}

#[derive(Default, Deserialize)]
struct Reply(Value);

impl Payload for Reply {}

#[derive(Deserialize)]
struct RefusalReply {
    error: RefusalDetail,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RefusalDetail {
    code: String,
    retry_after: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PlaceBody<'a> {
    name: &'a str,
    street: &'a str,
    city: &'a str,
    state: &'a str,
    postal_code: &'a str,
    country_code: &'a str,
    default_daily_price: f64,
}

#[derive(Deserialize)]
struct CreatedPlace {
    id: FlexibleId,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CredentialsBody<'a> {
    session_id: &'a str,
    credentials: TokenCredentials<'a>,
}

#[derive(Serialize)]
struct TokenCredentials<'a> {
    token: &'a str,
}

#[derive(Serialize)]
struct ImportBody {
    scope: &'static str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectSession {
    session_id: String,
}

#[derive(Deserialize)]
struct CredentialsAccepted {
    ok: Option<bool>,
    webhook: Option<WebhookReply>,
}

#[derive(Deserialize)]
struct WebhookReply {
    url: String,
}

#[derive(Deserialize)]
struct ConnectionPage {
    data: Vec<ConnectionRow>,
    #[serde(default)]
    pagination: Pagination,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionRow {
    id: FlexibleId,
    provider: String,
    external_account_id: Option<FlexibleId>,
    #[serde(default)]
    created_at: Option<Value>,
    #[serde(default)]
    webhook: Option<Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HostedConnectBody<'a> {
    redirect_url: &'a str,
    state: &'a str,
    allowed_providers: [&'a str; 1],
}

#[derive(Deserialize)]
struct HostedSession {
    url: String,
}

#[derive(Deserialize)]
struct SwitchedPlace {
    active: bool,
}

#[derive(Serialize)]
struct ActiveBody {
    active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundPlaces {
    pub places: Vec<Place>,
    pub importing: bool,
}

#[derive(Deserialize)]
struct PlacePage {
    data: Vec<PlaceRow>,
    #[serde(default)]
    pagination: Pagination,
    #[serde(default, rename = "importNotice")]
    import_notice: Option<ImportNotice>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ImportNotice {
    imports: Vec<RunningImport>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RunningImport {
    still_importing: Vec<String>,
}

impl ImportNotice {
    fn places_still_coming(&self) -> bool {
        self.imports.is_empty()
            || self.imports.iter().any(|running| {
                running
                    .still_importing
                    .iter()
                    .any(|stage| stage == LISTINGS_STAGE)
            })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlaceSheet {
    name: Option<String>,
    public_name: Option<String>,
    address: Option<SheetAddress>,
    currency: Option<String>,
    latitude: Option<FlexibleNumber>,
    longitude: Option<FlexibleNumber>,
    thumbnail_url: Option<String>,
    content: Option<SheetContent>,
    details: Option<SheetDetails>,
    pricing: Option<SheetPricing>,
    photos: Option<Vec<SheetPhoto>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SheetAddress {
    street: Option<String>,
    line1: Option<String>,
    line2: Option<String>,
    city: Option<String>,
    state: Option<String>,
    postal_code: Option<String>,
    country_code: Option<String>,
}

#[derive(Deserialize)]
struct SheetContent {
    name: Option<String>,
    summary: Option<String>,
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SheetDetails {
    property_type: Option<String>,
    property_type_category: Option<String>,
    room_type_category: Option<String>,
    bedrooms: Option<FlexibleNumber>,
    bathrooms: Option<FlexibleNumber>,
    beds: Option<FlexibleNumber>,
    person_capacity: Option<FlexibleNumber>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SheetPricing {
    currency: Option<String>,
    base_price: Option<FlexibleNumber>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SheetPhoto {
    url: Option<String>,
    sort_order: Option<FlexibleNumber>,
}

#[derive(Deserialize)]
struct PlaceRow {
    id: FlexibleId,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    currency: String,
    #[serde(default)]
    channels: Vec<String>,
    #[serde(default)]
    accounts: Vec<PlaceAccount>,
}

#[derive(Deserialize)]
struct PlaceAccount {
    provider: String,
}

#[derive(Deserialize)]
struct PlaceDetails {
    capabilities: Capabilities,
}

#[derive(Deserialize)]
struct Capabilities {
    reservations: ReservationCapabilities,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReservationCapabilities {
    managed_by: String,
}

#[derive(Deserialize)]
struct ReservationPage {
    data: Vec<Value>,
    #[serde(default)]
    pagination: Pagination,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Pagination {
    next_cursor: Option<String>,
    has_more: bool,
}

#[derive(Deserialize)]
struct Calendar {
    #[serde(default)]
    currency: String,
    days: Vec<Day>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Day {
    date: NaiveDate,
    #[serde(default)]
    available: bool,
    price: Option<FlexibleNumber>,
    min_nights: Option<i64>,
}

#[derive(Serialize)]
struct NightsBody<'a> {
    dates: &'a [NaiveDate],
    #[serde(skip_serializing_if = "Option::is_none")]
    available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    price: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NightsWritten {
    #[serde(default)]
    kept_closed: Vec<KeptNight>,
}

#[derive(Deserialize)]
struct KeptNight {
    date: NaiveDate,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReservationBody<'a> {
    listing_id: i64,
    check_in: NaiveDate,
    check_out: NaiveDate,
    guest: &'a Guest,
    status: &'static str,
    platform: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    send_confirmation_email: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReservationReply {
    id: FlexibleId,
    listing_id: Option<FlexibleId>,
    property_id: Option<FlexibleId>,
    check_in: NaiveDate,
    check_out: NaiveDate,
    status: String,
    source: Option<String>,
    primary_guest: Option<GuestReply>,
    total_price: Option<FlexibleNumber>,
    financials: Option<Financials>,
    confirmation_code: Option<FlexibleId>,
    pms_reservation_id: Option<FlexibleId>,
    pms: Option<PmsReply>,
    booked_at: Option<Value>,
    created_at: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PmsReply {
    reservation_id: Option<FlexibleId>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GuestReply {
    first_name: Option<String>,
    last_name: Option<String>,
    email: Option<String>,
    phone: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Financials {
    total_price: Option<FlexibleNumber>,
    guest: Option<Value>,
    breakdown: Option<Value>,
}

#[derive(Deserialize)]
struct GuestCharges {
    fees: Option<Vec<FeeLine>>,
}

#[derive(Deserialize)]
struct FeeLine {
    name: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    amount: Option<FlexibleNumber>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PriceParts {
    cleaning_fee: Option<FlexibleNumber>,
}

#[derive(Default)]
struct Fees {
    cleaning_cents: Option<i64>,
    itemized: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelReply {
    status: String,
    #[serde(default)]
    already_cancelled: bool,
}

#[derive(Serialize)]
struct CancelBody<'a> {
    reason: &'a str,
}

fn dollars(cents: i64) -> f64 {
    cents as f64 / 100.0
}

fn cents(price: Option<FlexibleNumber>) -> Option<i64> {
    let price = price?.0;
    (0.0..=LARGEST_PRICE)
        .contains(&price)
        .then(|| (price * 100.0).round() as i64)
}

fn unreadable(what: &str) -> Error {
    Error::NoClearAnswer(format!("the {what} came back in a shape we cannot read"))
}

fn number(id: &FlexibleId, what: &str) -> Result<i64, Error> {
    id.0.parse()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| unreadable(what))
}

fn read<T: DeserializeOwned>(reply: Value, what: &str) -> Result<T, Error> {
    serde_json::from_value(reply).map_err(|_| unreadable(what))
}

fn one_record(reply: Value) -> Value {
    match reply {
        Value::Object(mut members) if members.get("data").is_some_and(Value::is_object) => {
            members.remove("data").unwrap_or_default()
        }
        other => other,
    }
}

fn status_of(status: &str) -> ReservationStatus {
    match status.to_ascii_lowercase().as_str() {
        "confirmed" => ReservationStatus::Confirmed,
        "pending" => ReservationStatus::Pending,
        "cancelled" | "canceled" => ReservationStatus::Cancelled,
        "completed" | "post_stay" => ReservationStatus::Completed,
        _ => ReservationStatus::Unknown,
    }
}

fn booking_number(number: Option<FlexibleId>) -> Option<String> {
    let number = number?.0;
    let number = number.trim();
    let usable = !number.is_empty() && number.chars().count() <= LONGEST_BOOKING_NUMBER;
    usable.then(|| number.to_owned())
}

fn moment(value: Option<Value>) -> Option<DateTime<Utc>> {
    value?.as_str()?.parse().ok()
}

fn note_for_the_host(reservation: &NewReservation) -> String {
    let payment = if reservation.pays_here {
        NOTE_WE_TAKE_PAYMENT
    } else {
        NOTE_GUEST_PAYS_HOST
    };
    format!(
        "Booked on Better Guests. Our booking code: {}. {payment}",
        reservation.our_code
    )
}

fn part<T: serde::de::DeserializeOwned>(value: Option<&Value>) -> Option<T> {
    T::deserialize(value?).ok()
}

fn fees_in(money: &Financials) -> Fees {
    let lines = part::<GuestCharges>(money.guest.as_ref())
        .and_then(|guest| guest.fees)
        .unwrap_or_default();
    let cleaning: Vec<&FeeLine> = lines
        .iter()
        .filter(|line| {
            [&line.kind, &line.name]
                .into_iter()
                .flatten()
                .any(|label| pms::is_cleaning(label))
        })
        .collect();
    let from_parts = || cents(part::<PriceParts>(money.breakdown.as_ref())?.cleaning_fee);
    Fees {
        cleaning_cents: if cleaning.is_empty() {
            from_parts()
        } else {
            cleaning.iter().map(|line| cents(line.amount)).sum()
        },
        itemized: !lines.is_empty() && cleaning.is_empty(),
    }
}

fn reservation_from(reply: Value) -> Result<Reservation, Error> {
    const WHAT: &str = "booking";
    let reply: ReservationReply = read(one_record(reply), WHAT)?;
    let place = reply
        .listing_id
        .or(reply.property_id)
        .ok_or_else(|| unreadable(WHAT))?;
    let fees = reply.financials.as_ref().map(fees_in).unwrap_or_default();
    Ok(Reservation {
        id: number(&reply.id, WHAT)?,
        place_id: number(&place, WHAT)?,
        check_in: reply.check_in,
        check_out: reply.check_out,
        status: status_of(&reply.status),
        source: reply.source.unwrap_or_default(),
        guest: reply.primary_guest.map(|guest| Guest {
            first_name: guest.first_name.unwrap_or_default(),
            last_name: guest.last_name.unwrap_or_default(),
            email: guest.email.unwrap_or_default(),
            phone: guest.phone,
        }),
        total_cents: cents(
            reply
                .financials
                .and_then(|money| money.total_price)
                .or(reply.total_price),
        ),
        cleaning_cents: fees.cleaning_cents,
        fees_listed: fees.itemized,
        confirmation_code: booking_number(reply.confirmation_code),
        pms_reservation_id: booking_number(reply.pms_reservation_id)
            .or_else(|| booking_number(reply.pms.and_then(|pms| pms.reservation_id))),
        booked_at: moment(reply.booked_at),
        first_seen_at: moment(reply.created_at),
    })
}

fn is_connection_handle(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || ":._-".contains(character))
}

fn record_from(row: ConnectionRow) -> Result<ConnectionRecord, Error> {
    let record_id = row.id.0.clone();
    let created_at = row
        .created_at
        .as_ref()
        .and_then(Value::as_str)
        .and_then(|moment| DateTime::parse_from_rfc3339(moment).ok())
        .map(|moment| moment.with_timezone(&Utc));
    let webhook_url = row
        .webhook
        .as_ref()
        .and_then(|webhook| webhook.get("url"))
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .map(str::to_owned);
    let connection = connection_from(row)?;
    Ok(ConnectionRecord {
        record_id,
        handle: connection.id,
        provider: connection.provider,
        created_at,
        webhook_url,
    })
}

fn connection_from(row: ConnectionRow) -> Result<Connection, Error> {
    const WHAT: &str = "connection";
    let account = row
        .external_account_id
        .filter(|account| !account.0.is_empty())
        .unwrap_or(row.id);
    let id = format!("{}:{}", row.provider, account.0);
    if row.provider.is_empty() || account.0.is_empty() || !is_connection_handle(&id) {
        return Err(unreadable(WHAT));
    }
    Ok(Connection {
        provider: row.provider,
        id,
    })
}

fn first_filled(values: &[Option<&String>]) -> String {
    values
        .iter()
        .flatten()
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn whole(number: Option<FlexibleNumber>) -> i64 {
    number.map_or(0, |number| number.0 as i64)
}

fn property_from(place_id: i64, sheet: PlaceSheet) -> pms::Property {
    let address = sheet.address.as_ref();
    let part = |pick: fn(&SheetAddress) -> Option<&String>| first_filled(&[address.and_then(pick)]);
    let content = sheet.content.as_ref();
    let details = sheet.details.as_ref();
    let detail = |pick: fn(&SheetDetails) -> Option<&String>| first_filled(&[details.and_then(pick)]);
    let pricing = sheet.pricing.as_ref();
    let mut photos: Vec<&SheetPhoto> = sheet.photos.iter().flatten().collect();
    photos.sort_by(|first, second| {
        let order = |photo: &SheetPhoto| photo.sort_order.map_or(f64::MAX, |order| order.0);
        order(first).total_cmp(&order(second))
    });
    let mut photo_urls: Vec<String> = photos
        .into_iter()
        .map(|photo| first_filled(&[photo.url.as_ref()]))
        .filter(|url| !url.is_empty())
        .collect();
    if photo_urls.is_empty() {
        photo_urls.extend(Some(first_filled(&[sheet.thumbnail_url.as_ref()])).filter(|url| !url.is_empty()));
    }
    let property_type = pms::property_type_named(&detail(|details| details.property_type.as_ref()));
    pms::Property {
        id: place_id.to_string(),
        title: first_filled(&[
            sheet.public_name.as_ref(),
            content.and_then(|content| content.name.as_ref()),
            sheet.name.as_ref(),
        ]),
        description: first_filled(&[
            content.and_then(|content| content.description.as_ref()),
            content.and_then(|content| content.summary.as_ref()),
        ]),
        address: Address {
            line1: first_filled(&[
                address.and_then(|address| address.line1.as_ref()),
                address.and_then(|address| address.street.as_ref()),
            ]),
            line2: part(|address| address.line2.as_ref()),
            city: part(|address| address.city.as_ref()),
            region: part(|address| address.state.as_ref()),
            postal_code: part(|address| address.postal_code.as_ref()),
            country_code: part(|address| address.country_code.as_ref()),
            latitude: sheet.latitude.map_or(0.0, |latitude| latitude.0),
            longitude: sheet.longitude.map_or(0.0, |longitude| longitude.0),
            ..Address::default()
        },
        listing_type: pms::room_type(
            &detail(|details| details.room_type_category.as_ref()).to_ascii_lowercase(),
        ),
        property_type: if property_type.is_empty() {
            pms::property_type_named(&detail(|details| details.property_type_category.as_ref()))
        } else {
            property_type
        },
        max_guests: whole(details.and_then(|details| details.person_capacity)),
        bedrooms: whole(details.and_then(|details| details.bedrooms)),
        beds: whole(details.and_then(|details| details.beds)),
        bathrooms: details
            .and_then(|details| details.bathrooms)
            .map_or(0.0, |bathrooms| bathrooms.0),
        nightly_cents: cents(pricing.and_then(|pricing| pricing.base_price)).unwrap_or_default(),
        currency: first_filled(&[
            pricing.and_then(|pricing| pricing.currency.as_ref()),
            sheet.currency.as_ref(),
        ]),
        photo_urls,
    }
}

fn place_from(row: PlaceRow) -> Result<Place, Error> {
    let mut channels = row.channels;
    for account in row.accounts {
        if !channels.contains(&account.provider) {
            channels.push(account.provider);
        }
    }
    Ok(Place {
        id: number(&row.id, "place")?,
        name: row.name,
        active: row.status == "active",
        currency: row.currency,
        channels,
    })
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base_url: String,
    api_key: ApiKey,
    calls: Arc<AtomicU32>,
    most_calls: Option<u32>,
}

impl Client {
    pub fn new(settings: &Settings) -> Self {
        Self {
            http: new_api_client(),
            base_url: settings.base_url.clone(),
            api_key: settings.api_key.clone(),
            calls: Arc::default(),
            most_calls: None,
        }
    }

    pub fn with_call_cap(mut self, most: u32) -> Self {
        self.most_calls = Some(most);
        self
    }

    pub fn calls_made(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }

    pub async fn list_connections(&self) -> Result<Vec<Connection>, Error> {
        self.connection_rows()
            .await?
            .into_iter()
            .map(connection_from)
            .collect()
    }

    pub async fn connection_record(
        &self,
        record_id: &str,
    ) -> Result<Option<ConnectionRecord>, Error> {
        if !is_connection_handle(record_id) {
            return Ok(None);
        }
        self.connection_rows()
            .await?
            .into_iter()
            .find(|row| row.id.0 == record_id)
            .map(record_from)
            .transpose()
    }

    async fn connection_rows(&self) -> Result<Vec<ConnectionRow>, Error> {
        const WHAT: &str = "list of connections";
        let page: ConnectionPage = read(
            self.call(self.http.get(self.address("connect"))).await?,
            WHAT,
        )?;
        if page.pagination.has_more {
            return Err(Error::NoClearAnswer(format!("the {WHAT} did not end")));
        }
        Ok(page.data)
    }

    pub async fn open_hosted_connect(
        &self,
        provider: &str,
        redirect_url: &str,
        state: &str,
    ) -> Result<String, Error> {
        let body = HostedConnectBody {
            redirect_url,
            state,
            allowed_providers: [provider],
        };
        let request = self.with_body(self.http.post(self.address("connect")), &body)?;
        let session: HostedSession =
            read(one_record(self.call(request).await?), "Connect session")?;
        if !session.url.starts_with("https://") {
            return Err(unreadable("Connect session"));
        }
        Ok(session.url)
    }

    pub async fn connect_hospitable(&self, token: &str) -> Result<HospitableConnection, Error> {
        let token = token.trim();
        if token.is_empty() {
            return Err(Error::InvalidCredentials);
        }
        let known = self.list_connections().await?;
        let opened = self.with_body(
            self.http.post(self.address("connect/hospitable")),
            &json!({}),
        )?;
        let session: ConnectSession =
            read(one_record(self.call(opened).await?), "connect session")?;
        let body = CredentialsBody {
            session_id: &session.session_id,
            credentials: TokenCredentials { token },
        };
        let request = self.with_body(
            self.http
                .post(self.address("connect/hospitable/credentials")),
            &body,
        )?;
        let accepted: CredentialsAccepted =
            read(one_record(self.call(request).await?), "connection")?;
        if accepted.ok == Some(false) {
            return Err(Error::NoClearAnswer(
                "Repull did not confirm the Hospitable connection".to_owned(),
            ));
        }
        let mut created = self
            .list_connections()
            .await?
            .into_iter()
            .filter(|connection| connection.provider == HOSPITABLE && !known.contains(connection));
        match (created.next(), created.next()) {
            (Some(connection), None) => Ok(HospitableConnection {
                connection_id: connection.id,
                webhook_url: accepted.webhook.map(|webhook| webhook.url),
            }),
            _ => Err(Error::NoClearAnswer(
                "could not tell which connection is the new Hospitable one".to_owned(),
            )),
        }
    }

    pub async fn import_listings(&self, connection_id: &str) -> Result<ImportStart, Error> {
        if !is_connection_handle(connection_id) {
            return Err(Error::NotFound);
        }
        let address = self.address(&format!("connections/{connection_id}/imports"));
        let request = self.with_body(self.http.post(address), &ImportBody { scope: "listings" })?;
        match self.call(request).await {
            Ok(_) => Ok(ImportStart::Started),
            Err(Error::Refused { status, code })
                if status == ALREADY_IMPORTING_STATUS && code != RECONNECT_NEEDED_CODE =>
            {
                Ok(ImportStart::AlreadyImported)
            }
            Err(other) => Err(other),
        }
    }

    pub async fn create_listing(&self, place: &NewPlace) -> Result<i64, Error> {
        let body = PlaceBody {
            name: &place.name,
            street: &place.street,
            city: &place.city,
            state: &place.state,
            postal_code: &place.postal_code,
            country_code: &place.country_code,
            default_daily_price: dollars(place.nightly_cents),
        };
        let request = self.with_body(self.http.post(self.address("listings")), &body)?;
        let created: CreatedPlace = read(one_record(self.call(request).await?), "new place")?;
        number(&created.id, "new place")
    }

    pub async fn deactivate_listing(&self, place_id: i64) -> Result<(), Error> {
        let address = self.address(&format!("listings/{place_id}"));
        let reply = self.call(self.http.delete(address)).await?;
        let place: SwitchedPlace = read(one_record(reply), "hidden place")?;
        if place.active {
            return Err(Error::NoClearAnswer("the place is still active".to_owned()));
        }
        Ok(())
    }

    pub async fn activate_listing(&self, place_id: i64) -> Result<(), Error> {
        let address = self.address(&format!("listings/{place_id}"));
        let request = self.with_body(self.http.patch(address), &ActiveBody { active: true })?;
        let place: SwitchedPlace = read(one_record(self.call(request).await?), "shown place")?;
        if !place.active {
            return Err(Error::NoClearAnswer(
                "the place is still inactive".to_owned(),
            ));
        }
        Ok(())
    }

    pub async fn active_properties(&self) -> Result<Vec<Place>, Error> {
        Ok(self.properties("active", None).await?.places)
    }

    pub async fn all_properties(&self) -> Result<Vec<Place>, Error> {
        Ok(self.properties("all", None).await?.places)
    }

    pub async fn connection_places(&self, connection_id: &str) -> Result<FoundPlaces, Error> {
        if !is_connection_handle(connection_id) {
            return Err(Error::NotFound);
        }
        self.properties("active", Some(connection_id)).await
    }

    pub async fn place_sheet(&self, place_id: i64) -> Result<pms::Property, Error> {
        let request = self
            .http
            .get(self.address(&format!("listings/{place_id}")))
            .query(&[("include", PLACE_SHEET_PARTS)]);
        let sheet: PlaceSheet = read(one_record(self.call(request).await?), "place")?;
        Ok(property_from(place_id, sheet))
    }

    async fn properties(&self, status: &str, account: Option<&str>) -> Result<FoundPlaces, Error> {
        let mut places = Vec::new();
        let mut importing = false;
        let mut cursor: Option<String> = None;
        for _ in 0..MOST_PAGES {
            let mut query = vec![("status", status), ("limit", PLACES_PER_PAGE)];
            if let Some(account) = account {
                query.push(("account", account));
            }
            if let Some(cursor) = &cursor {
                query.push(("cursor", cursor));
            }
            let request = self.http.get(self.address("properties")).query(&query);
            let page: PlacePage = read(self.call(request).await?, "list of places")?;
            importing |= page
                .import_notice
                .is_some_and(|notice| notice.places_still_coming());
            for row in page.data {
                places.push(place_from(row)?);
            }
            if !page.pagination.has_more {
                return Ok(FoundPlaces { places, importing });
            }
            cursor = page.pagination.next_cursor;
            if cursor.is_none() {
                return Err(unreadable("list of places"));
            }
        }
        Err(Error::NoClearAnswer(
            "the list of places did not end".to_owned(),
        ))
    }

    pub async fn is_connected(&self, place_id: i64) -> Result<bool, Error> {
        const WHAT: &str = "place";
        let address = self.address(&format!("listings/{place_id}"));
        let reply = self.call(self.http.get(address)).await?;
        let place: PlaceDetails = read(one_record(reply), WHAT)?;
        match place.capabilities.reservations.managed_by.as_str() {
            CONNECTED => Ok(true),
            HELD_BY_REPULL => Ok(false),
            _ => Err(unreadable(WHAT)),
        }
    }

    pub async fn availability(
        &self,
        place_id: i64,
        first_night: NaiveDate,
        last_night: NaiveDate,
    ) -> Result<Vec<Night>, Error> {
        let request = self
            .http
            .get(self.address(&format!("availability/{place_id}")))
            .query(&[
                ("from", first_night.to_string()),
                ("to", last_night.to_string()),
            ]);
        let calendar: Calendar = read(one_record(self.call(request).await?), "calendar")?;
        if !["", DOLLARS].contains(&calendar.currency.as_str()) {
            return Err(Error::NotInDollars);
        }
        Ok(calendar
            .days
            .into_iter()
            .map(|day| Night {
                date: day.date,
                available: day.available,
                price_cents: cents(day.price),
                minimum_nights: day.min_nights,
            })
            .collect())
    }

    pub async fn set_availability(
        &self,
        place_id: i64,
        nights: &[NaiveDate],
        change: NightChange,
    ) -> Result<Vec<NaiveDate>, Error> {
        let body = NightsBody {
            dates: nights,
            available: change.available,
            price: change.price_cents.map(dollars),
        };
        let address = self.address(&format!("availability/{place_id}"));
        let request = self.with_body(self.http.put(address), &body)?;
        let written: NightsWritten = read(one_record(self.call(request).await?), "calendar")?;
        Ok(written
            .kept_closed
            .into_iter()
            .map(|night| night.date)
            .collect())
    }

    pub async fn create_reservation(
        &self,
        reservation: &NewReservation,
        idempotency_key: &str,
    ) -> Result<Reservation, Error> {
        let body = ReservationBody {
            listing_id: reservation.place_id,
            check_in: reservation.check_in,
            check_out: reservation.check_out,
            guest: &reservation.guest,
            status: "confirmed",
            platform: "direct",
            notes: reservation
                .connected
                .then(|| note_for_the_host(reservation)),
            send_confirmation_email: reservation.connected.then_some(false),
        };
        let request = self
            .with_body(self.http.post(self.address("reservations")), &body)?
            .header("Idempotency-Key", idempotency_key);
        reservation_from(self.call(request).await?)
    }

    pub async fn reservation(&self, reservation_id: i64) -> Result<Reservation, Error> {
        let address = self.address(&format!("reservations/{reservation_id}"));
        reservation_from(self.call(self.http.get(address)).await?)
    }

    pub async fn reservations_on(
        &self,
        place_id: i64,
        check_in: NaiveDate,
        check_out: NaiveDate,
    ) -> Result<Vec<Reservation>, Error> {
        let found = self
            .reservations_around(place_id, check_in, LOOK_AROUND_CHECK_IN)
            .await?;
        Ok(found
            .into_iter()
            .filter(|reservation| {
                reservation.check_in == check_in && reservation.check_out == check_out
            })
            .collect())
    }

    pub async fn reservations_near(
        &self,
        place_id: i64,
        check_in: NaiveDate,
    ) -> Result<Vec<Reservation>, Error> {
        self.reservations_around(place_id, check_in, LOOK_NEAR_CHECK_IN)
            .await
    }

    async fn reservations_around(
        &self,
        place_id: i64,
        check_in: NaiveDate,
        around: Days,
    ) -> Result<Vec<Reservation>, Error> {
        const WHAT: &str = "list of bookings";
        let request = self.http.get(self.address("reservations")).query(&[
            ("property_id", place_id.to_string()),
            ("check_in_after", (check_in - around).to_string()),
            ("check_in_before", (check_in + around).to_string()),
            ("limit", RESERVATIONS_PER_PAGE.to_owned()),
        ]);
        let page: ReservationPage = read(self.call(request).await?, WHAT)?;
        if page.pagination.has_more {
            return Err(Error::NoClearAnswer(format!("the {WHAT} did not end")));
        }
        let found = page
            .data
            .into_iter()
            .map(reservation_from)
            .collect::<Result<Vec<_>, Error>>()?;
        Ok(found
            .into_iter()
            .filter(|reservation| reservation.place_id == place_id)
            .collect())
    }

    pub async fn cancel_reservation(
        &self,
        reservation_id: i64,
        reason: &str,
    ) -> Result<bool, Error> {
        let address = self.address(&format!("reservations/{reservation_id}/cancel"));
        let request = self.with_body(self.http.post(address), &CancelBody { reason })?;
        let reply = one_record(self.call(request).await?);
        let cancelled: CancelReply = read(reply, "cancelled booking")?;
        if status_of(&cancelled.status) != ReservationStatus::Cancelled {
            return Err(Error::NoClearAnswer(
                "the booking is not marked cancelled".to_owned(),
            ));
        }
        Ok(cancelled.already_cancelled)
    }

    fn address(&self, path: &str) -> String {
        format!("{}/v1/{path}", self.base_url)
    }

    fn with_body(
        &self,
        request: RequestBuilder,
        body: &impl Serialize,
    ) -> Result<RequestBuilder, Error> {
        with_json(request, body).map_err(|error| self.unclear(&error))
    }

    fn unclear(&self, error: &pms::Error) -> Error {
        Error::NoClearAnswer(self.without_key(&error.to_string()))
    }

    fn without_key(&self, text: &str) -> String {
        text.replace(self.api_key.expose(), HIDDEN)
    }

    fn count_call(&self) -> Result<(), Error> {
        let most = self.most_calls.unwrap_or(u32::MAX);
        self.calls
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |made| {
                (made < most).then(|| made + 1)
            })
            .map(drop)
            .map_err(|_| Error::CallCapReached { most })
    }

    async fn call(&self, request: RequestBuilder) -> Result<Value, Error> {
        self.count_call()?;
        let mut refusal = None;
        let answer = send_json::<Reply>(
            &self.http,
            request.bearer_auth(self.api_key.expose()),
            Instant::now() + CALL_DEADLINE,
            |status, body| {
                refusal = Some(self.refusal(status, body));
                pms::Error::ProviderBusy
            },
        )
        .await;
        match refusal {
            Some(refusal) => Err(refusal),
            None => answer
                .map(|Reply(reply)| reply)
                .map_err(|error| self.unclear(&error)),
        }
    }

    fn refusal(&self, status: StatusCode, body: &[u8]) -> Error {
        let detail = serde_json::from_slice::<RefusalReply>(body)
            .map(|reply| reply.error)
            .unwrap_or_default();
        let code: String = self
            .without_key(&detail.code)
            .chars()
            .take(LONGEST_CODE)
            .collect();
        match (status, code.as_str()) {
            (_, INVALID_CREDENTIALS_CODE) => Error::InvalidCredentials,
            (_, "listing_inactive") => Error::ListingInactive,
            (_, "idempotency_key_reused") => Error::KeyReused,
            (_, code) if DATES_TAKEN_CODES.contains(&code) => Error::DatesTaken,
            (_, code) if SURELY_MADE_CODES.contains(&code) => Error::BookedOutOfSight,
            (_, KEY_IN_USE_CODE) => Error::NoClearAnswer(format!("code {code:?}")),
            (StatusCode::TOO_MANY_REQUESTS, _) => Error::RateLimited {
                retry_after: detail.retry_after.map(Duration::from_secs),
            },
            (StatusCode::UNAUTHORIZED, _) => Error::KeyRefused,
            (StatusCode::NOT_FOUND, _) => Error::NotFound,
            (StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_EARLY, _) => {
                Error::NoClearAnswer(format!("status {}", status.as_u16()))
            }
            (status, _) if status.is_client_error() => Error::Refused {
                status: status.as_u16(),
                code,
            },
            (status, code) => {
                Error::NoClearAnswer(format!("status {}, code {code:?}", status.as_u16()))
            }
        }
    }
}
