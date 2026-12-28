use std::collections::BTreeMap;

use async_trait::async_trait;
use reqwest::StatusCode;
use reqwest::header::CONTENT_TYPE;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tokio::time::Instant;
use unicode_general_category::{GeneralCategory, get_general_category};
use url::Url;

use super::client::{
    FlexibleId, FlexibleNumber, Payload, complete_each, detail_address, failed, fetch_token,
    get_json, go_order, new_api_client, post_json,
};
use super::countries::country_code;
use super::hospitable_calendar::{CalendarReply, answer_for_logs, calendar_ahead};
use super::markup::plain_text;
use super::property_types::property_type_named;
use super::text::{first_filled, form_encode, go_lower};
use super::{
    Authorizer, Charge, Credentials, Error, Grant, GuestDetails, Guests, MAX_PROPERTIES, Property,
    QuoteRequest, Quoter, Source, StayQuote, StayRule,
};
use crate::listings::{Address, ListingType};

const HOSPITABLE_ADDRESS: &str = "https://public.api.hospitable.com";
const HOSPITABLE_AUTH_ADDRESS: &str = "https://auth.hospitable.com";
const HOSPITABLE_DOMAIN: &str = "hospitable.com";
const PAGE_SIZE: usize = 100;
const DATE_FIELDS: [&str; 2] = ["checkin", "checkout"];
const GUEST_DETAILS_FIELD: &str = "guest_details.";
const PARTY_FIELD: &str = "guests";
const MAX_LABEL_CHARS: usize = 80;
const MAX_CHARGES: usize = 40;

pub struct HospitableSource {
    pub(super) client: reqwest::Client,
    pub(super) address: String,
    auth_address: String,
    client_id: String,
    client_secret: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Coordinates {
    latitude: FlexibleNumber,
    longitude: FlexibleNumber,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct HospitableStreet {
    number: FlexibleId,
    street: String,
    city: String,
    state: String,
    postcode: FlexibleId,
    country: String,
    country_name: String,
    coordinates: Coordinates,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Capacity {
    max: FlexibleNumber,
    bedrooms: FlexibleNumber,
    beds: FlexibleNumber,
    bathrooms: FlexibleNumber,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct HospitableProperty {
    id: FlexibleId,
    name: String,
    public_name: String,
    summary: String,
    description: String,
    picture: String,
    currency: String,
    address: HospitableStreet,
    property_type: String,
    room_type: String,
    capacity: Capacity,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PropertyPage {
    data: Vec<HospitableProperty>,
}

impl Payload for PropertyPage {}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Image {
    url: String,
    order: FlexibleNumber,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Images {
    data: Vec<Image>,
}

impl Payload for Images {}

#[derive(Serialize)]
struct QuoteBody<'a> {
    checkin_date: String,
    checkout_date: String,
    guests: &'a Guests,
    #[serde(skip_serializing_if = "Option::is_none")]
    guest_details: Option<&'a GuestDetails>,
}

impl<'a> From<&'a QuoteRequest> for QuoteBody<'a> {
    fn from(request: &'a QuoteRequest) -> Self {
        Self {
            checkin_date: request.checkin.format("%Y-%m-%d").to_string(),
            checkout_date: request.checkout.format("%Y-%m-%d").to_string(),
            guests: &request.guests,
            guest_details: (!request.guest.email.trim().is_empty()).then_some(&request.guest),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Refusal {
    errors: BTreeMap<String, Value>,
    reason_phrase: Value,
    message: Value,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Amount {
    amount: FlexibleNumber,
    label: String,
}

#[derive(Default)]
struct Total(Amount);

impl<'de> Deserialize<'de> for Total {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let entry = match Value::deserialize(deserializer)? {
            Value::Array(entries) => entries.into_iter().next().unwrap_or_default(),
            other => other,
        };
        Ok(Self(serde_json::from_value(entry).unwrap_or_default()))
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Totals {
    sub_total: Total,
    total: Total,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Financials {
    taxes: Vec<Amount>,
    fees: Vec<Amount>,
    discounts: Vec<Amount>,
    totals: Totals,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct QuoteData {
    quote_id: FlexibleId,
    booking_url: String,
    currency: String,
    financials: Financials,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct QuoteReply {
    data: QuoteData,
}

impl Payload for QuoteReply {}

impl HospitableSource {
    pub fn new(client_id: impl Into<String>, client_secret: impl Into<String>) -> Self {
        Self {
            client: new_api_client(),
            address: HOSPITABLE_ADDRESS.to_owned(),
            auth_address: HOSPITABLE_AUTH_ADDRESS.to_owned(),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
        }
    }

    pub fn with_base_url(mut self, address: impl Into<String>) -> Self {
        self.address = address.into();
        self
    }

    pub fn with_auth_url(mut self, address: impl Into<String>) -> Self {
        self.auth_address = address.into();
        self
    }

    async fn token(
        &self,
        grant_type: &str,
        (proof_name, proof): (&str, &str),
        deadline: Instant,
    ) -> Result<Grant, Error> {
        let body = serde_json::to_vec(&BTreeMap::from([
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
            ("grant_type", grant_type),
            (proof_name, proof),
        ]))
        .map_err(failed)?;
        let request = self
            .client
            .post(format!("{}/oauth/token", self.auth_address))
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        Ok(fetch_token(&self.client, request, deadline).await?.grant())
    }

    async fn add_price(&self, authorization: &str, property: &mut Property, deadline: Instant) {
        let Some(address) = calendar_ahead(&self.address, &property.id) else {
            return;
        };
        let headers = [("authorization", authorization)];
        match get_json::<CalendarReply>(&self.client, &address, &headers, deadline).await {
            Ok(calendar) => {
                if let Some((nightly_cents, currency)) = calendar.usual_night() {
                    property.nightly_cents = nightly_cents;
                    property.currency = first_filled(&[&currency, &property.currency]);
                }
            }
            Err(error) => {
                tracing::warn!(property_id = property.id, %error, "Leave out a Hospitable price");
            }
        }
    }

    async fn add_photos(&self, authorization: &str, property: &mut Property, deadline: Instant) {
        let Some(address) =
            detail_address(&self.address, "/v2/properties/", &property.id, "/images")
        else {
            return;
        };
        let headers = [("authorization", authorization)];
        let Ok(mut response) = get_json::<Images>(&self.client, &address, &headers, deadline).await
        else {
            return;
        };
        response
            .data
            .sort_by(|first, second| go_order(first.order.0, second.order.0));
        let photos: Vec<String> = response
            .data
            .into_iter()
            .map(|image| image.url)
            .filter(|url| !url.is_empty())
            .collect();
        if !photos.is_empty() {
            property.photo_urls = photos;
        }
    }
}

#[async_trait]
impl Authorizer for HospitableSource {
    fn authorize_url(&self, state: &str) -> String {
        let query = form_encode(&[
            ("client_id", &self.client_id),
            ("response_type", "code"),
            ("state", state),
        ]);
        format!("{}/oauth/authorize?{query}", self.auth_address)
    }

    async fn exchange(&self, code: &str, deadline: Instant) -> Result<Grant, Error> {
        self.token("authorization_code", ("code", code), deadline)
            .await
    }

    async fn refresh(&self, refresh_token: &str, deadline: Instant) -> Result<Grant, Error> {
        self.token("refresh_token", ("refresh_token", refresh_token), deadline)
            .await
    }
}

#[async_trait]
impl Source for HospitableSource {
    async fn properties(
        &self,
        credentials: &Credentials,
        deadline: Instant,
    ) -> Result<Vec<Property>, Error> {
        let authorization = format!("Bearer {}", credentials.secret);
        let headers = [("authorization", authorization.as_str())];
        let mut properties = Vec::new();
        let mut page = 1;
        while properties.len() < MAX_PROPERTIES {
            let address = format!(
                "{}/v2/properties?page={page}&per_page={PAGE_SIZE}",
                self.address
            );
            let response: PropertyPage =
                get_json(&self.client, &address, &headers, deadline).await?;
            let received = response.data.len();
            properties.extend(response.data.into_iter().map(HospitableProperty::property));
            if received < PAGE_SIZE {
                break;
            }
            page += 1;
        }
        let authorization = authorization.as_str();
        let (properties, _) = complete_each(properties, |mut property| async move {
            self.add_price(authorization, &mut property, deadline).await;
            self.add_photos(authorization, &mut property, deadline)
                .await;
            (property, Ok(()))
        })
        .await;
        Ok(properties)
    }
}

#[async_trait]
impl Quoter for HospitableSource {
    async fn quote(
        &self,
        access_token: &str,
        request: &QuoteRequest,
        deadline: Instant,
    ) -> Result<StayQuote, Error> {
        let address = Some(request.property_id.as_str())
            .filter(|id| !id.is_empty())
            .and_then(|id| detail_address(&self.address, "/v2/properties/", id, "/quote"))
            .ok_or_else(|| failed("unusable property id"))?;
        let authorization = format!("Bearer {access_token}");
        let headers = [("authorization", authorization.as_str())];
        let mut body = QuoteBody::from(request);
        let mut details_may_be_refused = false;
        let refused = |status: StatusCode, reply: &[u8]| {
            tracing::warn!(
                property_id = request.property_id,
                checkin = %request.checkin,
                checkout = %request.checkout,
                status = status.as_u16(),
                answer = answer_for_logs(reply, &request.guest),
                "Hospitable refused a quote"
            );
            quote_refusal(status, reply)
        };
        let first = post_json::<QuoteReply>(
            &self.client,
            &address,
            &headers,
            &body,
            deadline,
            |status, reply| {
                details_may_be_refused =
                    invalid_request(status) || field_problem(reply) == FieldProblem::GuestDetails;
                refused(status, reply)
            },
        )
        .await;
        let reply = match first {
            Err(_) if body.guest_details.is_some() && details_may_be_refused => {
                body.guest_details = None;
                post_json(&self.client, &address, &headers, &body, deadline, refused).await?
            }
            outcome => outcome?,
        };
        reply.data.stay_quote()
    }
}

fn invalid_request(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
    )
}

#[derive(Debug, PartialEq, Eq)]
enum FieldProblem {
    GuestDetails,
    Taken,
    Rule(StayRule),
    Other,
}

fn mentions(text: &str, words: &[&str]) -> bool {
    words.iter().any(|word| text.contains(word))
}

fn field_problem(body: &[u8]) -> FieldProblem {
    let refusal: Refusal = serde_json::from_slice(body).unwrap_or_default();
    let fields: Vec<String> = refusal.errors.keys().map(|key| go_lower(key)).collect();
    let names = |prefix: &str| fields.iter().any(|field| field.starts_with(prefix));
    if names(GUEST_DETAILS_FIELD) {
        return FieldProblem::GuestDetails;
    }
    if names(PARTY_FIELD) {
        return FieldProblem::Rule(StayRule::PartyRefused);
    }
    let said = refusal
        .errors
        .values()
        .map(Value::to_string)
        .chain([
            refusal.reason_phrase.to_string(),
            refusal.message.to_string(),
        ])
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if mentions(&said, &["night", "stay"]) {
        if mentions(&said, &["minimum", "at least"]) {
            return FieldProblem::Rule(StayRule::TooShort(None));
        }
        if mentions(&said, &["maximum", "at most"]) {
            return FieldProblem::Rule(StayRule::TooLong);
        }
    }
    if DATE_FIELDS.iter().any(|date| names(date)) {
        if mentions(&said, &["notice"]) {
            FieldProblem::Rule(StayRule::ShortNotice)
        } else if mentions(&said, &["availab", "booked", "reserved", "overlap"]) {
            FieldProblem::Taken
        } else {
            FieldProblem::Rule(StayRule::DatesRefused)
        }
    } else {
        FieldProblem::Other
    }
}

pub(super) fn quote_refusal(status: StatusCode, body: &[u8]) -> Error {
    match status {
        StatusCode::UNAUTHORIZED => Error::CredentialsRefused,
        StatusCode::CONFLICT => Error::DatesUnavailable,
        StatusCode::TOO_MANY_REQUESTS => Error::ProviderBusy,
        StatusCode::FORBIDDEN => Error::DirectBookingRefused,
        status if invalid_request(status) => match field_problem(body) {
            FieldProblem::GuestDetails => {
                failed(format!("status {}: guest details", status.as_u16()))
            }
            FieldProblem::Taken => Error::DatesUnavailable,
            FieldProblem::Rule(rule) => Error::AgainstRule(rule),
            FieldProblem::Other => Error::DirectBookingRefused,
        },
        client if client.is_client_error() => Error::DirectBookingRefused,
        other => failed(format!("status {}", other.as_u16())),
    }
}

pub(super) fn hospitable_checkout_link(address: &str) -> Option<String> {
    let link = Url::parse(address).ok()?;
    let host = link.host_str().unwrap_or_default().to_ascii_lowercase();
    let on_hospitable = link.scheme() == "https"
        && link.username().is_empty()
        && link.password().is_none()
        && link.port().is_none()
        && host
            .strip_suffix(HOSPITABLE_DOMAIN)
            .is_some_and(|subdomain| subdomain.len() > 1 && subdomain.ends_with('.'));
    on_hospitable.then(|| link.to_string())
}

fn whole_cents(amount: &Amount) -> i64 {
    amount.amount.0.round() as i64
}

fn short_label(label: &str, fallback_label: &str) -> String {
    first_filled(&[label.trim(), fallback_label])
        .chars()
        .take(MAX_LABEL_CHARS)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn charges(amounts: Vec<Amount>, fallback_label: &str, room: &mut usize) -> Vec<Charge> {
    let taken = amounts.len().min(*room);
    *room -= taken;
    amounts
        .into_iter()
        .take(taken)
        .map(|amount| Charge {
            amount_cents: whole_cents(&amount),
            label: short_label(&amount.label, fallback_label),
        })
        .collect()
}

fn sum(charges: &[Charge]) -> i64 {
    charges.iter().fold(0_i64, |total, charge| {
        total.saturating_add(charge.amount_cents)
    })
}

impl QuoteData {
    fn stay_quote(self) -> Result<StayQuote, Error> {
        if self.quote_id.0.is_empty() {
            return Err(failed("quote without an id"));
        }
        let booking_url = hospitable_checkout_link(&self.booking_url)
            .ok_or_else(|| failed("checkout link outside Hospitable"))?;
        let currency = self.currency.trim().to_ascii_uppercase();
        if currency.is_empty() {
            return Err(failed("quote without a currency"));
        }
        let totals = &self.financials.totals;
        let total_cents = whole_cents(&totals.total.0);
        if total_cents <= 0 {
            return Err(failed("quote without a total"));
        }
        let stay_cents = whole_cents(&totals.sub_total.0);
        let mut room = MAX_CHARGES;
        let fees = charges(self.financials.fees, "Fee", &mut room);
        let mut discounts = charges(self.financials.discounts, "Discount", &mut room);
        for discount in &mut discounts {
            discount.amount_cents = -discount.amount_cents.abs();
        }
        let taxes = charges(self.financials.taxes, "Tax", &mut room);
        let (fees_cents, discounts_cents, taxes_cents) = (sum(&fees), sum(&discounts), sum(&taxes));
        let lines_cents = stay_cents
            .saturating_add(fees_cents)
            .saturating_add(discounts_cents)
            .saturating_add(taxes_cents);
        if lines_cents != total_cents {
            tracing::warn!(
                stay_cents,
                fees_cents,
                discounts_cents,
                taxes_cents,
                lines_cents,
                total_cents,
                "Hospitable quote lines do not add up to its total"
            );
        }
        Ok(StayQuote {
            quote_id: self.quote_id.0,
            booking_url,
            currency,
            stay_cents,
            fees,
            discounts,
            taxes,
            total_cents,
        })
    }
}

pub(super) fn room_type(name: &str) -> ListingType {
    match name {
        "entire_home" => ListingType::ENTIRE_PLACE,
        "private_room" => ListingType::PRIVATE_ROOM,
        "shared_room" => ListingType::SHARED_ROOM,
        _ => ListingType::default(),
    }
}

fn whole_description(summary: &str, description: &str) -> String {
    let (summary, description) = (plain_text(summary), plain_text(description));
    if description.contains(&summary) {
        description
    } else if summary.contains(&description) {
        summary
    } else {
        format!("{summary}\n\n{description}")
    }
}

impl HospitableProperty {
    fn property(self) -> Property {
        let (line1, line2) = street_lines(&self.address.number.0, &self.address.street);
        let country = first_filled(&[&self.address.country, &self.address.country_name]);
        Property {
            id: self.id.0,
            title: first_filled(&[&self.public_name, &self.name]),
            description: whole_description(&self.summary, &self.description),
            address: Address {
                line1,
                line2,
                city: self.address.city,
                region: self.address.state,
                postal_code: self.address.postcode.0,
                country_code: country_code(&country),
                latitude: self.address.coordinates.latitude.0,
                longitude: self.address.coordinates.longitude.0,
                ..Address::default()
            },
            listing_type: room_type(&go_lower(&self.room_type)),
            property_type: property_type_named(&self.property_type),
            max_guests: self.capacity.max.0 as i64,
            bedrooms: self.capacity.bedrooms.0 as i64,
            beds: self.capacity.beds.0 as i64,
            bathrooms: self.capacity.bathrooms.0,
            nightly_cents: 0,
            currency: self.currency,
            photo_urls: Some(self.picture)
                .filter(|picture| !picture.is_empty())
                .into_iter()
                .collect(),
        }
    }
}

pub(super) fn street_lines(number: &str, street: &str) -> (String, String) {
    let (number, street) = (number.trim(), street.trim());
    if street.is_empty() || number.is_empty() {
        return (street.to_owned(), String::new());
    }
    let starts_with_digit = street
        .chars()
        .next()
        .is_some_and(|first| get_general_category(first) == GeneralCategory::DecimalNumber);
    if starts_with_digit {
        return (street.to_owned(), number.to_owned());
    }
    (format!("{number} {street}"), String::new())
}
