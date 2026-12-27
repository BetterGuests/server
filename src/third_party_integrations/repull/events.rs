use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use tracing::Instrument;

use super::{BadSignature, Error, Link, SIGNATURE_HEADER, Syncer, WebhookSecret, verify_signature};
use crate::third_party_integrations::pms::client::FlexibleId;
use crate::web;

const MAX_EVENT_BYTES: usize = 512 << 10;
const DATE_LENGTH: usize = 10;
const LONGEST_NAME: usize = 255;
const RESERVATION_EVENTS: &str = "reservation.";
const EVENT_ID_HEADER: &str = "X-Repull-Event-Id";

#[derive(Debug, thiserror::Error)]
enum Refusal {
    #[error("{0:?} signature")]
    Signature(BadSignature),
    #[error("unreadable event")]
    Unreadable,
    #[error("{0}")]
    NotSaved(Error),
}

#[derive(Deserialize)]
struct Event {
    event: String,
    #[serde(default, rename = "eventId")]
    event_id: String,
    #[serde(default)]
    data: EventData,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct EventData {
    object: Option<EventObject>,
}

#[derive(Deserialize)]
struct EventObject {
    #[serde(rename = "listingId")]
    listing_id: Option<FlexibleId>,
    id: Option<FlexibleId>,
    #[serde(rename = "checkIn")]
    check_in: Option<Value>,
}

fn read(body: &[u8], id_beside_it: &str) -> Option<Event> {
    let mut event: Event = serde_json::from_slice(body).ok()?;
    if event.event_id.is_empty() {
        id_beside_it.clone_into(&mut event.event_id);
    }
    let usable = !event.event_id.is_empty()
        && event.event_id.chars().count() <= LONGEST_NAME
        && event.event.chars().count() <= LONGEST_NAME;
    usable.then_some(event)
}

pub struct EventReceiver {
    secret: WebhookSecret,
    link: Arc<Link>,
    syncer: Arc<Syncer>,
}

impl EventReceiver {
    pub fn new(link: Arc<Link>, syncer: Arc<Syncer>) -> Option<Self> {
        let secret = link.settings.webhook_secret.clone()?;
        Some(Self {
            secret,
            link,
            syncer,
        })
    }

    async fn receive(
        &self,
        signature: &str,
        id_beside_it: &str,
        body: &[u8],
        now: DateTime<Utc>,
    ) -> Result<(), Refusal> {
        verify_signature(self.secret.expose(), signature, body, now).map_err(Refusal::Signature)?;
        let event = read(body, id_beside_it).ok_or(Refusal::Unreadable)?;
        let object = event.data.object;
        let number = |id: &Option<FlexibleId>| id.as_ref().and_then(|id| id.0.parse::<i64>().ok());
        let place_id = object
            .as_ref()
            .and_then(|object| number(&object.listing_id));
        if let (Some(place_id), Some(object)) = (place_id, &object)
            && event.event.starts_with(RESERVATION_EVENTS)
        {
            let check_in = object
                .check_in
                .as_ref()
                .and_then(|date| date.as_str()?.get(..DATE_LENGTH)?.parse().ok());
            self.link
                .store
                .ask_site_looks(place_id, number(&object.id), check_in)
                .await
                .map_err(Refusal::NotSaved)?;
        }
        let to_sync = self
            .link
            .store
            .receive_event(&event.event_id, &event.event, place_id)
            .await
            .map_err(Refusal::NotSaved)?;
        if let Some(listing_id) = to_sync {
            let syncer = self.syncer.clone();
            tokio::spawn(
                async move {
                    if let Err(error) = syncer.sync_listing(listing_id).await {
                        tracing::error!(%listing_id, %error, "Sync after a Repull event, the job will try again");
                    }
                }
                .in_current_span(),
            );
        }
        Ok(())
    }
}

pub async fn webhook(
    State(receiver): State<Arc<EventReceiver>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    };
    let Some(body) = web::read_body(body, MAX_EVENT_BYTES).await else {
        return web::error(StatusCode::PAYLOAD_TOO_LARGE, "the event is too large");
    };
    let received = receiver
        .receive(
            header(SIGNATURE_HEADER),
            header(EVENT_ID_HEADER),
            &body,
            Utc::now(),
        )
        .await;
    let refusal = match received {
        Ok(()) => return web::json(StatusCode::OK, &serde_json::json!({ "received": true })),
        Err(refusal) => refusal,
    };
    match refusal {
        Refusal::Signature(_) => {
            tracing::warn!("Repull event refused: {refusal}");
            web::error(StatusCode::BAD_REQUEST, "invalid signature")
        }
        Refusal::Unreadable => {
            tracing::error!("Repull event refused: {refusal}");
            web::error(StatusCode::BAD_REQUEST, "unreadable event")
        }
        Refusal::NotSaved(_) => {
            tracing::error!("Repull event will be sent again: {refusal}");
            web::error(StatusCode::INTERNAL_SERVER_ERROR, "try again")
        }
    }
}
