use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use chrono::{DateTime, Days, NaiveDate, Utc};
use futures_util::stream;
use serde_json::{Map, Value, json};
use tokio::sync::Barrier;

pub const KEY: &str = "sk_live_pretend_repull_key";
pub const HOSPITABLE_TOKEN: &str = "pretend-hospitable-access-token";

const NIGHTS_SEEDED: u64 = 365;
const MOST_NIGHTS_PER_READ: i64 = 366;
const PLACES_PER_PAGE: usize = 100;
const FIRST_PLACE_ID: i64 = 4_000;
const FIRST_RESERVATION_ID: i64 = 210_000;
const FIRST_HOSPITABLE_ACCOUNT_ID: i64 = 88_000;
const LONGEST_STATE: usize = 500;
const DIRECT_BOOKING_FIELDS: [&str; 12] = [
    "listingId",
    "checkIn",
    "checkOut",
    "guest",
    "status",
    "platform",
    "guestCount",
    "adults",
    "children",
    "checkInTime",
    "checkOutTime",
    "currency",
];
const CONNECTED_BOOKING_FIELDS: [&str; 2] = ["notes", "sendConfirmationEmail"];

type Answer = (u16, Value);

#[derive(Clone)]
pub struct FakeNight {
    pub open: bool,
    pub price: f64,
}

#[derive(Clone)]
pub struct FakePlace {
    pub name: String,
    pub active: bool,
    pub currency: &'static str,
    pub checks_dates: bool,
    pub nights: BTreeMap<NaiveDate, FakeNight>,
}

#[derive(Clone)]
pub struct FakeReservation {
    pub place_id: i64,
    pub check_in: NaiveDate,
    pub check_out: NaiveDate,
    pub status: &'static str,
    pub source: &'static str,
    pub guest: Value,
}

impl FakeReservation {
    pub fn from_airbnb(place_id: i64, check_in: NaiveDate, check_out: NaiveDate) -> Self {
        Self {
            place_id,
            check_in,
            check_out,
            status: "confirmed",
            source: "airbnb",
            guest: json!({ "firstName": "Someone", "lastName": "Else" }),
        }
    }

    fn shown(&self, id: i64) -> Value {
        json!({
            "id": id.to_string(),
            "listingId": self.place_id.to_string(),
            "checkIn": self.check_in,
            "checkOut": self.check_out,
            "status": self.status,
            "source": self.source,
            "confirmationCode": format!("DIR-{id}"),
            "pmsReservationId": format!("PMS-{id}"),
            "primaryGuest": self.guest,
            "totalPrice": "0.00",
            "financials": { "totalPrice": 0, "currency": "USD" }
        })
    }

    fn listed(&self, id: i64) -> Value {
        json!({
            "id": id.to_string(),
            "propertyId": self.place_id.to_string(),
            "checkIn": self.check_in,
            "checkOut": self.check_out,
            "status": self.status.to_uppercase(),
            "source": self.source.to_uppercase(),
            "confirmationCode": format!("DIR-{id}"),
            "pmsReservationId": format!("PMS-{id}"),
            "primaryGuest": self.guest
        })
    }

    fn holds(&self, place_id: i64, night: NaiveDate) -> bool {
        self.place_id == place_id
            && self.status == "confirmed"
            && self.check_in <= night
            && night < self.check_out
    }
}

#[derive(Clone)]
pub struct FakeConnection {
    pub provider: &'static str,
    pub account_id: String,
    pub imported: bool,
    pub created_at: DateTime<Utc>,
}

impl FakeConnection {
    pub fn handle(&self) -> String {
        format!("{}:{}", self.provider, self.account_id)
    }
}

pub struct Plan {
    pub takes_effect: bool,
    pub answer_arrives: bool,
    pub answer_instead: Option<Answer>,
}

pub struct World {
    pub places: BTreeMap<i64, FakePlace>,
    pub reservations: BTreeMap<i64, FakeReservation>,
    pub reservation_dollars: BTreeMap<i64, f64>,
    pub reservation_fees: BTreeMap<i64, Value>,
    pub reservation_details: BTreeMap<i64, Value>,
    pub kept_answers: HashMap<String, (String, Value, Answer)>,
    pub connections: Vec<FakeConnection>,
    pub open_sessions: Vec<String>,
    pub plans: VecDeque<Plan>,
    pub plans_for: Vec<(&'static str, Plan)>,
    pub calls: Vec<(String, Value)>,
    pub places_per_page: usize,
    pub first_place_id: i64,
    pub first_reservation_id: i64,
    pub held_at: Option<Arc<Barrier>>,
    pub hospitable_listings: Vec<(FakePlace, Value)>,
    pub place_accounts: BTreeMap<i64, String>,
    pub place_sheets: BTreeMap<i64, Value>,
    pub import_reads_before_done: usize,
    pub pending_import: Option<String>,
}

impl Default for World {
    fn default() -> Self {
        Self {
            places: BTreeMap::new(),
            reservations: BTreeMap::new(),
            reservation_dollars: BTreeMap::new(),
            reservation_fees: BTreeMap::new(),
            reservation_details: BTreeMap::new(),
            kept_answers: HashMap::new(),
            connections: Vec::new(),
            open_sessions: Vec::new(),
            plans: VecDeque::new(),
            plans_for: Vec::new(),
            calls: Vec::new(),
            places_per_page: PLACES_PER_PAGE,
            first_place_id: FIRST_PLACE_ID,
            first_reservation_id: FIRST_RESERVATION_ID,
            held_at: None,
            hospitable_listings: Vec::new(),
            place_accounts: BTreeMap::new(),
            place_sheets: BTreeMap::new(),
            import_reads_before_done: 0,
            pending_import: None,
        }
    }
}

struct Call<'a> {
    method: &'a str,
    path: &'a str,
    query: HashMap<String, String>,
    body: &'a Value,
}

fn refused(status: u16, code: &str) -> Answer {
    (
        status,
        json!({ "error": {
            "code": code,
            "message": "The pretend Repull refused this call.",
            "fix": "Look at the code.",
            "docs_url": format!("https://repull.dev/docs/errors/{code}"),
            "request_id": "req_pretend"
        } }),
    )
}

fn date_in(value: &Value) -> Option<NaiveDate> {
    value.as_str()?.parse().ok()
}

fn nights_between(first: NaiveDate, end: NaiveDate) -> impl Iterator<Item = NaiveDate> {
    first.iter_days().take_while(move |night| *night < end)
}

fn is_kept((status, body): &Answer) -> bool {
    let code = body["error"]["code"].as_str().unwrap_or_default();
    *status < 500 && ![408, 425, 429].contains(status) && code != "listing_inactive"
}

impl World {
    fn is_free(&self, place_id: i64, night: NaiveDate) -> bool {
        let open = self
            .places
            .get(&place_id)
            .and_then(|place| place.nights.get(&night))
            .is_some_and(|night| night.open);
        open && !self.is_held(place_id, night)
    }

    fn is_held(&self, place_id: i64, night: NaiveDate) -> bool {
        self.reservations
            .values()
            .any(|reservation| reservation.holds(place_id, night))
    }

    fn active_place(&self, id: Option<i64>) -> Result<i64, Answer> {
        let found = id.and_then(|id| self.places.get(&id).map(|place| (id, place.active)));
        match found {
            Some((id, true)) => Ok(id),
            Some((_, false)) => Err(refused(403, "listing_inactive")),
            None => Err(refused(404, "not_found")),
        }
    }

    fn answer(&mut self, call: &Call) -> Answer {
        let parts: Vec<&str> = call.path.trim_matches('/').split('/').collect();
        let id = parts.get(2).and_then(|id| id.parse::<i64>().ok());
        let outcome = match (call.method, parts.as_slice()) {
            ("POST", ["v1", "listings"]) => self.create_place(call.body),
            ("GET", ["v1", "listings", _]) => self.read_place(id, &call.query),
            ("DELETE", ["v1", "listings", _]) => self.switch_place(id, false),
            ("PATCH", ["v1", "listings", _]) => match call.body["active"].as_bool() {
                Some(active) => self.switch_place(id, active),
                None => Err(refused(422, "invalid_params")),
            },
            ("GET", ["v1", "connect"]) => Ok(self.list_connections()),
            ("POST", ["v1", "connect"]) => self.open_picker(call.body),
            ("POST", ["v1", "connect", "hospitable"]) => Ok(self.open_session()),
            ("POST", ["v1", "connect", "hospitable", "credentials"]) => {
                self.accept_credentials(call.body)
            }
            ("POST", ["v1", "connections", handle, "imports"]) => {
                self.start_import(handle, call.body)
            }
            ("GET", ["v1", "properties"]) => self.list_places(&call.query),
            ("GET", ["v1", "availability", _]) => self.read_nights(id, &call.query),
            ("PUT", ["v1", "availability", _]) => self.write_nights(id, call.body),
            ("POST", ["v1", "reservations"]) => self.book(call.body),
            ("GET", ["v1", "reservations"]) => self.list_reservations(&call.query),
            ("GET", ["v1", "reservations", _]) => self.read_reservation(id),
            ("POST", ["v1", "reservations", _, "cancel"]) => self.cancel(id),
            _ => Err(refused(404, "not_found")),
        };
        outcome.unwrap_or_else(|refusal| refusal)
    }

    fn list_connections(&self) -> Answer {
        let shown: Vec<Value> = self
            .connections
            .iter()
            .enumerate()
            .map(|(index, connection)| {
                json!({
                    "id": (index + 1).to_string(),
                    "provider": connection.provider,
                    "status": "active",
                    "externalAccountId": connection.account_id,
                    "createdAt": connection.created_at
                })
            })
            .collect();
        (
            200,
            json!({ "data": shown, "pagination": { "hasMore": false, "total": shown.len() } }),
        )
    }

    fn open_picker(&self, body: &Value) -> Result<Answer, Answer> {
        let state = body["state"].as_str().unwrap_or_default();
        if body["redirectUrl"].as_str().is_none() || state.len() > LONGEST_STATE {
            return Err(refused(422, "invalid_params"));
        }
        Ok((
            201,
            json!({
                "sessionId": "cs_pretend_picker",
                "url": "https://connect.pretend.test/cs_pretend_picker",
                "expiresAt": "2099-01-01T00:00:00Z",
                "state": state
            }),
        ))
    }

    fn open_session(&mut self) -> Answer {
        let session = format!(
            "cs_pretend_{}",
            self.open_sessions.len() + self.connections.len()
        );
        self.open_sessions.push(session.clone());
        (
            200,
            json!({
                "url": format!("https://connect.pretend.test/{session}"),
                "provider": "hospitable",
                "sessionId": session,
                "expiresAt": "2099-01-01T00:00:00Z"
            }),
        )
    }

    fn accept_credentials(&mut self, body: &Value) -> Result<Answer, Answer> {
        let session = body["sessionId"].as_str().unwrap_or_default();
        let opened = self
            .open_sessions
            .iter()
            .position(|open| open == session)
            .ok_or_else(|| refused(404, "not_found"))?;
        if body["credentials"]["token"].as_str() != Some(HOSPITABLE_TOKEN) {
            return Err(refused(422, "invalid_credentials"));
        }
        self.open_sessions.remove(opened);
        let account_id = FIRST_HOSPITABLE_ACCOUNT_ID + self.connections.len() as i64;
        self.connections.push(FakeConnection {
            provider: "hospitable",
            account_id: account_id.to_string(),
            imported: false,
            created_at: Utc::now(),
        });
        Ok((
            200,
            json!({
                "ok": true,
                "accountInfo": {},
                "webhook": {
                    "url": format!("https://api.pretend.test/webhooks/pms/hospitable?token=pretend-{account_id}"),
                    "status": "not_configured",
                    "lastReceivedAt": null,
                    "events": ["Reservations", "Messages", "Properties", "Reviews"]
                }
            }),
        ))
    }

    fn start_import(&mut self, handle: &str, body: &Value) -> Result<Answer, Answer> {
        let connection = self
            .connections
            .iter_mut()
            .find(|connection| connection.handle() == handle)
            .ok_or_else(|| refused(404, "not_found"))?;
        let scope = body["scope"].as_str().unwrap_or_default();
        if !["listings", "full"].contains(&scope) {
            return Err(refused(422, "invalid_params"));
        }
        if connection.imported {
            return Err(refused(409, "conflict"));
        }
        connection.imported = true;
        if self.import_reads_before_done == 0 {
            self.bring_in_listings(handle);
        } else {
            self.pending_import = Some(handle.to_owned());
        }
        Ok((
            202,
            json!({ "data": {
                "connection": handle,
                "scope": scope,
                "status": "queued",
                "queuedAt": "2099-01-01T00:00:00Z",
                "importId": "imp_pretend",
                "replacedImportId": null
            } }),
        ))
    }

    fn bring_in_listings(&mut self, handle: &str) {
        for (place, sheet) in self.hospitable_listings.clone() {
            let id = self
                .places
                .last_key_value()
                .map_or(self.first_place_id, |(id, _)| id + 1);
            self.places.insert(id, place);
            self.place_accounts.insert(id, handle.to_owned());
            self.place_sheets.insert(id, sheet);
        }
    }

    fn import_notice(handle: &str) -> Value {
        json!({
            "code": "import_in_progress",
            "countsFinal": false,
            "message": "An import is still running for this pretend account.",
            "fix": "Read again once the import completes.",
            "docsUrl": "https://repull.dev/docs/imports",
            "imports": [{
                "importId": "imp_pretend",
                "connection": handle,
                "provider": "hospitable",
                "channel": "Hospitable",
                "accountId": handle.split_once(':').map_or("", |(_, account)| account),
                "trigger": "connect",
                "startedAt": "2099-01-01T00:00:00Z",
                "lastActivityAt": "2099-01-01T00:00:00Z",
                "stillImporting": ["listings", "reservations"],
                "stages": [],
                "percent": null
            }]
        })
    }

    fn create_place(&mut self, body: &Value) -> Result<Answer, Answer> {
        let name = body["name"].as_str().filter(|name| !name.is_empty());
        let name = name.ok_or_else(|| refused(422, "invalid_params"))?;
        let nights: BTreeMap<NaiveDate, FakeNight> = match body["defaultDailyPrice"].as_f64() {
            Some(price) => (0..NIGHTS_SEEDED)
                .map(|step| {
                    let night = Utc::now().date_naive() + Days::new(step);
                    (night, FakeNight { open: true, price })
                })
                .collect(),
            None => BTreeMap::new(),
        };
        let id = self
            .places
            .last_key_value()
            .map_or(self.first_place_id, |(id, _)| id + 1);
        let seeded = nights.len();
        self.places.insert(
            id,
            FakePlace {
                name: name.to_owned(),
                active: true,
                currency: "USD",
                checks_dates: false,
                nights,
            },
        );
        Ok((
            201,
            json!({ "id": id.to_string(), "calendarDaysSeeded": seeded }),
        ))
    }

    fn read_place(
        &self,
        id: Option<i64>,
        query: &HashMap<String, String>,
    ) -> Result<Answer, Answer> {
        let id = self.active_place(id)?;
        let place = &self.places[&id];
        let managed_by = if place.checks_dates { "pms" } else { "repull" };
        let mut shown = json!({
            "id": id.to_string(),
            "name": place.name,
            "active": true,
            "currency": place.currency,
            "capabilities": { "reservations": { "managedBy": managed_by } }
        });
        if query.contains_key("include")
            && let Some(Value::Object(sheet)) = self.place_sheets.get(&id)
        {
            for (name, value) in sheet {
                shown[name] = value.clone();
            }
        }
        Ok((200, shown))
    }

    fn switch_place(&mut self, id: Option<i64>, active: bool) -> Result<Answer, Answer> {
        let place = id.and_then(|id| self.places.get_mut(&id));
        let place = place.ok_or_else(|| refused(404, "not_found"))?;
        place.active = active;
        Ok((
            200,
            json!({ "id": id.unwrap_or_default().to_string(), "active": active }),
        ))
    }

    fn list_places(&mut self, query: &HashMap<String, String>) -> Result<Answer, Answer> {
        let start: usize = match query.get("cursor") {
            Some(cursor) => cursor.parse().map_err(|_| refused(422, "invalid_params"))?,
            None => 0,
        };
        let account = query.get("account");
        let mut notice = None;
        if let Some(account) = account
            && self.pending_import.as_ref() == Some(account)
        {
            if self.import_reads_before_done > 0 {
                self.import_reads_before_done -= 1;
                notice = Some(Self::import_notice(account));
            } else {
                self.pending_import = None;
                self.bring_in_listings(account);
            }
        }
        let wanted = query.get("status").map_or("active", String::as_str);
        let matching: Vec<(&i64, &FakePlace)> = self
            .places
            .iter()
            .filter(|(_, place)| wanted == "all" || place.active == (wanted == "active"))
            .filter(|(id, _)| {
                account.is_none_or(|account| self.place_accounts.get(id) == Some(account))
            })
            .collect();
        let end = (start + self.places_per_page).min(matching.len());
        let page: Vec<Value> = matching
            .get(start..end)
            .unwrap_or_default()
            .iter()
            .map(|(id, place)| {
                json!({
                    "id": id.to_string(),
                    "name": place.name,
                    "currency": place.currency,
                    "status": if place.active { "active" } else { "inactive" },
                    "channels": []
                })
            })
            .collect();
        let more = end < matching.len();
        let mut answer = json!({
            "data": page,
            "pagination": {
                "nextCursor": more.then(|| end.to_string()),
                "hasMore": more,
                "total": matching.len()
            }
        });
        if let Some(notice) = notice {
            answer["importNotice"] = notice;
        }
        Ok((200, answer))
    }

    fn read_nights(
        &self,
        id: Option<i64>,
        query: &HashMap<String, String>,
    ) -> Result<Answer, Answer> {
        let id = self.active_place(id)?;
        let asked = |name: &str| query.get(name).and_then(|date| date.parse().ok());
        let window: Option<(NaiveDate, NaiveDate)> = asked("from").zip(asked("to"));
        let (from, to) = window
            .filter(|(from, to)| (*to - *from).num_days() < MOST_NIGHTS_PER_READ)
            .ok_or_else(|| refused(422, "invalid_params"))?;
        let mut days = Vec::new();
        let mut missing = Vec::new();
        for night in from.iter_days().take_while(|night| *night <= to) {
            match self.places[&id].nights.get(&night) {
                Some(stored) => days.push(json!({
                    "date": night,
                    "available": self.is_free(id, night),
                    "price": stored.price,
                    "minNights": 1,
                    "availableUnits": i32::from(self.is_free(id, night)),
                    "maxNights": null
                })),
                None => missing.push(night),
            }
        }
        Ok((
            200,
            json!({
                "propertyId": id.to_string(),
                "currency": self.places[&id].currency,
                "days": days,
                "coverage": {
                    "requestedDays": days.len() + missing.len(),
                    "coveredDays": days.len(),
                    "missingDates": missing
                }
            }),
        ))
    }

    fn write_nights(&mut self, id: Option<i64>, body: &Value) -> Result<Answer, Answer> {
        let id = self.active_place(id)?;
        let dates: Option<Vec<NaiveDate>> = body["dates"]
            .as_array()
            .and_then(|dates| dates.iter().map(date_in).collect());
        let dates = dates.ok_or_else(|| refused(422, "invalid_params"))?;
        let (open, price) = (body["available"].as_bool(), body["price"].as_f64());
        if dates.is_empty() || (open.is_none() && price.is_none()) {
            return Err(refused(422, "invalid_params"));
        }
        let mut kept_closed = Vec::new();
        for night in &dates {
            let held = self.is_held(id, *night);
            let Some(place) = self.places.get_mut(&id) else {
                continue;
            };
            let stored = place.nights.entry(*night).or_insert(FakeNight {
                open: true,
                price: 0.0,
            });
            if let Some(price) = price {
                stored.price = price;
            }
            if open == Some(true) && held {
                kept_closed.push(json!({
                    "listingId": id.to_string(),
                    "date": night,
                    "reason": "reservation_holds_night",
                    "reservation": null
                }));
            } else if let Some(open) = open {
                stored.open = open;
            }
        }
        Ok((
            200,
            json!({
                "listingIds": [id.to_string()],
                "dates": dates.len(),
                "synced": { "attempted": 0, "succeeded": 0, "failed": 0 },
                "keptClosed": kept_closed
            }),
        ))
    }

    fn book(&mut self, body: &Value) -> Result<Answer, Answer> {
        let invalid = || refused(422, "invalid_params");
        let fields = body.as_object().ok_or_else(invalid)?;
        let place_id = self.active_place(Some(body["listingId"].as_i64().ok_or_else(invalid)?))?;
        let connected = self.places[&place_id].checks_dates;
        let is_taken = |name: &str| {
            DIRECT_BOOKING_FIELDS.contains(&name)
                || (connected && CONNECTED_BOOKING_FIELDS.contains(&name))
        };
        if !fields.keys().all(|name| is_taken(name)) {
            return Err(refused(422, "unsupported_field"));
        }
        let (check_in, check_out) = date_in(&body["checkIn"])
            .zip(date_in(&body["checkOut"]))
            .filter(|(check_in, check_out)| check_in < check_out)
            .ok_or_else(invalid)?;
        let known = |name: &str, usual: &str, accepted: &[&str]| {
            accepted.contains(&body[name].as_str().unwrap_or(usual))
        };
        if body["guest"]["firstName"]
            .as_str()
            .is_none_or(str::is_empty)
            || !known("status", "confirmed", &["confirmed", "tentative"])
            || !known("platform", "direct", &["direct", "website", "owner"])
        {
            return Err(invalid());
        }
        let taken = nights_between(check_in, check_out).any(|night| !self.is_free(place_id, night));
        if connected && taken {
            return Err(refused(409, "pms_unavailable"));
        }
        let id = self
            .reservations
            .last_key_value()
            .map_or(self.first_reservation_id, |(id, _)| id + 1);
        self.reservations.insert(
            id,
            FakeReservation {
                place_id,
                check_in,
                check_out,
                status: "confirmed",
                source: "direct",
                guest: body["guest"].clone(),
            },
        );
        Ok((
            201,
            json!({
                "id": id.to_string(),
                "confirmationCode": format!("DIR-{id}"),
                "listingId": place_id.to_string(),
                "platform": "direct",
                "status": "confirmed",
                "checkIn": check_in,
                "checkOut": check_out,
                "guestId": null,
                "pms": { "reservationId": format!("PMS-{id}") },
                "totalPrice": 0,
                "currency": "USD"
            }),
        ))
    }

    fn known_reservation(&self, id: Option<i64>) -> Result<(i64, FakeReservation), Answer> {
        let found = id.and_then(|id| Some((id, self.reservations.get(&id)?.clone())));
        let (id, reservation) = found.ok_or_else(|| refused(404, "not_found"))?;
        self.active_place(Some(reservation.place_id))?;
        Ok((id, reservation))
    }

    fn read_reservation(&self, id: Option<i64>) -> Result<Answer, Answer> {
        let (id, reservation) = self.known_reservation(id)?;
        let mut shown = reservation.shown(id);
        if let Some(dollars) = self.reservation_dollars.get(&id) {
            shown["financials"]["totalPrice"] = json!(dollars);
        }
        if let Some(fees) = self.reservation_fees.get(&id) {
            shown["financials"]["guest"] = json!({ "fees": fees });
        }
        if let Some(details) = self.reservation_details.get(&id).and_then(Value::as_object) {
            for (name, detail) in details {
                shown[name] = detail.clone();
            }
        }
        Ok((200, shown))
    }

    fn list_reservations(&self, query: &HashMap<String, String>) -> Result<Answer, Answer> {
        let invalid = || refused(422, "invalid_params");
        let place_id: i64 = query
            .get("property_id")
            .and_then(|id| id.parse().ok())
            .ok_or_else(invalid)?;
        let limit = |name: &str| query.get(name).and_then(|date| date.parse().ok());
        let (after, before): (NaiveDate, NaiveDate) = limit("check_in_after")
            .zip(limit("check_in_before"))
            .ok_or_else(invalid)?;
        let found: Vec<Value> = self
            .reservations
            .iter()
            .filter(|(_, reservation)| {
                reservation.place_id == place_id && (after..=before).contains(&reservation.check_in)
            })
            .map(|(id, reservation)| reservation.listed(*id))
            .collect();
        Ok((
            200,
            json!({ "data": found, "pagination": { "hasMore": false, "total": found.len() } }),
        ))
    }

    fn cancel(&mut self, id: Option<i64>) -> Result<Answer, Answer> {
        let (id, reservation) = self.known_reservation(id)?;
        let mut answer = json!({
            "id": id.to_string(),
            "listingId": reservation.place_id.to_string(),
            "status": "cancelled",
            "checkIn": reservation.check_in,
            "checkOut": reservation.check_out,
            "cancelledIn": "repull"
        });
        if reservation.status == "cancelled" {
            answer["alreadyCancelled"] = json!(true);
        }
        if let Some(stored) = self.reservations.get_mut(&id) {
            stored.status = "cancelled";
        }
        Ok((200, answer))
    }

    fn answer_once(&mut self, key: Option<&str>, call: &Call) -> Answer {
        let Some(key) = key else {
            return self.answer(call);
        };
        if let Some((path, body, answer)) = self.kept_answers.get(key) {
            return if path == call.path && body == call.body {
                answer.clone()
            } else {
                refused(422, "idempotency_key_reused")
            };
        }
        let answer = self.answer(call);
        if is_kept(&answer) {
            self.kept_answers.insert(
                key.to_owned(),
                (call.path.to_owned(), call.body.clone(), answer.clone()),
            );
        }
        answer
    }

    fn handle(&mut self, headers: &HeaderMap, call: &Call) -> Option<Answer> {
        self.calls
            .push((format!("{} {}", call.method, call.path), call.body.clone()));
        let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
        if text(header::AUTHORIZATION.as_str()) != Some(format!("Bearer {KEY}").as_str()) {
            return Some(refused(401, "invalid_api_key"));
        }
        let made = format!("{} {}", call.method, call.path);
        let aimed = self
            .plans_for
            .iter()
            .position(|(aimed_at, _)| made.starts_with(aimed_at))
            .map(|found| self.plans_for.remove(found).1);
        let plan = aimed.or_else(|| self.plans.pop_front()).unwrap_or(Plan {
            takes_effect: true,
            answer_arrives: true,
            answer_instead: None,
        });
        let usual = plan
            .takes_effect
            .then(|| self.answer_once(text("Idempotency-Key"), call));
        if !plan.answer_arrives {
            return None;
        }
        plan.answer_instead.or(usual)
    }
}

pub struct FakeRepull {
    pub url: String,
    world: Arc<Mutex<World>>,
    server: tokio::task::JoinHandle<()>,
}

impl FakeRepull {
    pub async fn start() -> Self {
        let world = Arc::new(Mutex::new(World::default()));
        let shared = world.clone();
        let router = Router::new().fallback(move |request: Request| {
            let shared = shared.clone();
            async move { respond(&shared, request).await }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a free port for the pretend Repull");
        let address = listener.local_addr().expect("the pretend Repull's port");
        let server = tokio::spawn(async move {
            axum::serve(listener, router)
                .await
                .expect("the pretend Repull keeps running");
        });
        Self {
            url: format!("http://{address}"),
            world,
            server,
        }
    }

    pub fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().expect("the pretend Repull's records")
    }
}

impl Drop for FakeRepull {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn cut_off() -> Response {
    let nothing = stream::once(async { Err::<Bytes, _>(std::io::Error::other("cut off")) });
    Response::new(Body::from_stream(nothing))
}

async fn respond(world: &Mutex<World>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 1 << 20).await.unwrap_or_default();
    let body = if body.is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_slice(&body).unwrap_or_default()
    };
    let query = url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
        .into_owned()
        .collect();
    let call = Call {
        method: parts.method.as_str(),
        path: parts.uri.path(),
        query,
        body: &body,
    };
    let records = || world.lock().expect("the pretend Repull's records");
    let held_at = records().held_at.take();
    if let Some(held_at) = held_at {
        held_at.wait().await;
        held_at.wait().await;
    }
    let answer = records().handle(&parts.headers, &call);
    match answer {
        Some((status, body)) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            axum::Json(body),
        )
            .into_response(),
        None => cut_off(),
    }
}
