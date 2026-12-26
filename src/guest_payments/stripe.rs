use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::steps::Seen;
use super::{Checkout, Error};
use crate::stripe_api::{Client, Form, StripeFailure, query_escape};

const API_VERSION: &str = "2026-12-16.endive";
const SESSIONS: &str = "/v1/checkout/sessions";
const INTENTS: &str = "/v1/payment_intents";
const STRIPE_TIMEOUT: Duration = Duration::from_secs(20);
const CHECKOUT_LASTS: TimeDelta = TimeDelta::minutes(31);
const HOLD_NOTICE: &str =
    "Your card will be held, and charged only if the host accepts your request.";
const DEFINITE_REFUSALS: [u16; 2] = [400, 402];
const CARD_ERROR: &str = "card_error";
const TRY_AGAIN_LATER: &str = "processing_error";
const HOLD_EXPIRED: [&str; 2] = [
    "charge_expired_for_capture",
    "capture_charge_authorization_expired",
];

#[derive(Clone)]
pub struct StripeGateway {
    client: Client,
    trips_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedCheckout {
    pub session_id: String,
    pub url: String,
}

pub(crate) async fn within<T>(
    action: &'static str,
    call: impl Future<Output = Result<T, StripeFailure>>,
) -> Result<T, Error> {
    match tokio::time::timeout(STRIPE_TIMEOUT, call).await {
        Ok(outcome) => outcome.map_err(|failure| Error::Stripe { action, failure }),
        Err(_) => Err(Error::TimedOut { action }),
    }
}

pub fn card_refused(error: &Error) -> bool {
    let Error::Stripe {
        failure: StripeFailure::Api(refusal),
        ..
    } = error
    else {
        return false;
    };
    let try_again_later =
        refusal.code == TRY_AGAIN_LATER || refusal.decline_code == TRY_AGAIN_LATER;
    DEFINITE_REFUSALS.contains(&refusal.status)
        && !try_again_later
        && (refusal.kind == CARD_ERROR || HOLD_EXPIRED.contains(&refusal.code.as_str()))
}

pub(crate) fn text(object: &Value, field: &str) -> String {
    object[field].as_str().unwrap_or_default().to_owned()
}

pub(crate) fn unreadable(action: &'static str, problem: &str) -> Error {
    Error::Stripe {
        action,
        failure: StripeFailure::Unreadable(problem.to_owned()),
    }
}

pub(crate) fn required(action: &'static str, object: &Value, field: &str) -> Result<String, Error> {
    Some(text(object, field))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| unreadable(action, &format!("the reply had no {field}")))
}

pub(crate) fn booking_of(object: &Value) -> Option<Uuid> {
    object["metadata"]["booking_id"].as_str()?.parse().ok()
}

fn intent_seen(action: &'static str, intent: &Value, booking_id: Uuid) -> Result<Seen, Error> {
    if booking_of(intent) != Some(booking_id) {
        return Err(unreadable(action, "the payment is for another booking"));
    }
    let intent_id = required(action, intent, "id")?;
    let charge = &intent["latest_charge"];
    Ok(match intent["status"].as_str().unwrap_or_default() {
        "requires_payment_method" => Seen::HoldLost,
        "requires_capture" => Seen::Held {
            intent_id,
            charge_id: text(charge, "id"),
        },
        "succeeded" => Seen::Charged {
            intent_id,
            charge_id: required(action, charge, "id")?,
            transfer_id: text(charge, "transfer"),
            charged_at: charge["balance_transaction"]["created"]
                .as_i64()
                .and_then(|seconds| DateTime::from_timestamp(seconds, 0)),
        },
        "canceled" => Seen::Gone,
        state => Seen::Unexpected {
            state: state.to_owned(),
        },
    })
}

impl StripeGateway {
    pub fn new(client: &Client, web_url: &str) -> Self {
        Self {
            client: client.with_version(API_VERSION),
            trips_url: format!("{}/trips", web_url.trim().trim_end_matches('/')),
        }
    }

    pub async fn open_checkout(
        &self,
        checkout: &Checkout,
        now: DateTime<Utc>,
    ) -> Result<OpenedCheckout, Error> {
        const ACTION: &str = "open checkout";
        let booking_id = checkout.booking_id.to_string();
        let trip_url = format!("{}/{booking_id}", self.trips_url);
        let mut form = Form::default();
        form.add("mode", "payment")
            .add("allowed_payment_method_types[0]", "card")
            .add("wallet_options[link][display]", "never")
            .add("adaptive_pricing[enabled]", "false")
            .add("line_items[0][quantity]", "1")
            .add("line_items[0][price_data][currency]", "usd")
            .add(
                "line_items[0][price_data][unit_amount]",
                checkout.amount_cents.to_string(),
            )
            .add(
                "line_items[0][price_data][product_data][name]",
                &*checkout.description,
            )
            .add("payment_intent_data[capture_method]", "manual")
            .add(
                "payment_intent_data[application_fee_amount]",
                checkout.fee_cents.to_string(),
            )
            .add(
                "payment_intent_data[transfer_data][destination]",
                &*checkout.destination_account,
            )
            .add("payment_intent_data[metadata][booking_id]", &*booking_id)
            .add("metadata[booking_id]", &*booking_id)
            .add("custom_text[submit][message]", HOLD_NOTICE)
            .add("expires_at", (now + CHECKOUT_LASTS).timestamp().to_string())
            .add("success_url", &*trip_url)
            .add("cancel_url", &*trip_url);
        let key = format!("guest-checkout-{booking_id}");
        let session: Value = within(ACTION, self.client.post(SESSIONS, &form, Some(&key))).await?;
        Ok(OpenedCheckout {
            session_id: required(ACTION, &session, "id")?,
            url: required(ACTION, &session, "url")?,
        })
    }

    pub async fn look(
        &self,
        booking_id: Uuid,
        session_id: Option<&str>,
        intent_id: Option<&str>,
    ) -> Result<Seen, Error> {
        const ACTION: &str = "look up guest payment";
        let mut query = Form::default();
        if let Some(intent_id) = intent_id {
            query.add("expand[0]", "latest_charge.balance_transaction");
            let path = format!("{INTENTS}/{}", query_escape(intent_id));
            let intent: Value = within(ACTION, self.client.get(&path, &query)).await?;
            return intent_seen(ACTION, &intent, booking_id);
        }
        let Some(session_id) = session_id else {
            return Ok(Seen::NoCheckout);
        };
        query.add(
            "expand[0]",
            "payment_intent.latest_charge.balance_transaction",
        );
        let path = format!("{SESSIONS}/{}", query_escape(session_id));
        let session: Value = within(ACTION, self.client.get(&path, &query)).await?;
        if booking_of(&session) != Some(booking_id) {
            return Err(unreadable(ACTION, "the checkout is for another booking"));
        }
        match session["status"].as_str().unwrap_or_default() {
            "open" => Ok(Seen::Open {
                url: text(&session, "url"),
            }),
            "expired" => Ok(Seen::Gone),
            "complete" => intent_seen(ACTION, &session["payment_intent"], booking_id),
            _ => Err(unreadable(ACTION, "the checkout had no known status")),
        }
    }

    pub async fn booking_named_by(
        &self,
        kind: &str,
        object_id: &str,
    ) -> Result<Option<Uuid>, Error> {
        let object_id = query_escape(object_id);
        let path = if kind.starts_with("checkout.session.") {
            format!("{SESSIONS}/{object_id}")
        } else {
            format!("{INTENTS}/{object_id}")
        };
        let found: Value = within(
            "read the payment in an event",
            self.client.get(&path, &Form::default()),
        )
        .await?;
        Ok(booking_of(&found))
    }

    pub async fn end_checkout(&self, session_id: &str) -> Result<(), Error> {
        let path = format!("{SESSIONS}/{}/expire", query_escape(session_id));
        let key = format!("guest-checkout-end-{}", Uuid::new_v4());
        let _: Value = within(
            "end checkout",
            self.client.post(&path, &Form::default(), Some(&key)),
        )
        .await?;
        Ok(())
    }

    pub async fn capture(&self, intent_id: &str, key: &str) -> Result<(), Error> {
        let path = format!("{INTENTS}/{}/capture", query_escape(intent_id));
        let _: Value = within(
            "charge the held card",
            self.client.post(&path, &Form::default(), Some(key)),
        )
        .await?;
        Ok(())
    }

    pub async fn release(&self, intent_id: &str, key: &str) -> Result<(), Error> {
        let path = format!("{INTENTS}/{}/cancel", query_escape(intent_id));
        let _: Value = within(
            "release the hold",
            self.client.post(&path, &Form::default(), Some(key)),
        )
        .await?;
        Ok(())
    }
}
