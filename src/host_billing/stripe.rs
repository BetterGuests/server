use std::collections::HashMap;

use async_trait::async_trait;
use chrono::TimeDelta;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use uuid::Uuid;

use super::{Account, Card, CardSetup, Charge, Error, FeeResult, Gateway, OneOffCharge};
use crate::stripe_api::{Client, Form, StripeFailure, query_escape};
use crate::web;

const METADATA_HOST_ID: &str = "metadata[host_id]";
const METADATA_BOOKING_ID: &str = "metadata[booking_id]";
const METADATA_REFERENCE: &str = "metadata[reference]";
const BOOKING_ID_KEY: &str = "booking_id";
const FEE_DESCRIPTION: &str = "Better Guests booking fee";
const CLOCK_SLACK: TimeDelta = TimeDelta::minutes(10);
const PROCESSING: &str = "processing";
const SUCCEEDED: &str = "succeeded";
const IDEMPOTENCY_ERROR: &str = "idempotency_error";
const ALREADY_REFUNDED: &str = "charge_already_refunded";
const PAGE_LIMIT: &str = "100";
const ALREADY_GONE: &str = "resource_missing";
const PAYMENT_INTENTS: &str = "/v1/payment_intents";

#[derive(Default, Deserialize)]
#[serde(default)]
struct Identified {
    #[serde(deserialize_with = "web::null_as_default")]
    id: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CreatedSetupIntent {
    #[serde(deserialize_with = "web::null_as_default")]
    client_secret: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SetupIntent {
    #[serde(deserialize_with = "web::null_as_default")]
    status: String,
    #[serde(deserialize_with = "expandable")]
    customer: Option<Value>,
    #[serde(deserialize_with = "expandable")]
    payment_method: Option<Value>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PaymentMethod {
    #[serde(deserialize_with = "web::null_as_default")]
    id: String,
    card: Option<PaymentMethodCard>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PaymentMethodCard {
    #[serde(deserialize_with = "web::null_as_default")]
    fingerprint: String,
    #[serde(deserialize_with = "web::null_as_default")]
    brand: String,
    #[serde(deserialize_with = "web::null_as_default")]
    last4: String,
    #[serde(deserialize_with = "web::null_as_default")]
    exp_month: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    exp_year: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PaymentIntent {
    #[serde(deserialize_with = "web::null_as_default")]
    id: String,
    #[serde(deserialize_with = "web::null_as_default")]
    status: String,
    #[serde(deserialize_with = "web::null_as_default")]
    metadata: HashMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PaymentIntentList {
    #[serde(deserialize_with = "web::null_as_default")]
    data: Vec<PaymentIntent>,
    #[serde(deserialize_with = "web::null_as_default")]
    has_more: bool,
}

fn expandable<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    match Option::<Value>::deserialize(deserializer)? {
        None => Ok(None),
        Some(Value::String(id)) => Ok(Some(serde_json::json!({ "id": id }))),
        Some(object @ Value::Object(_)) => Ok(Some(object)),
        Some(_) => Err(serde::de::Error::custom("expected an id or an object")),
    }
}

fn expanded<T: serde::de::DeserializeOwned>(
    action: &'static str,
    value: Value,
) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|cause| Error::Stripe {
        action,
        failure: StripeFailure::Unreadable(cause.to_string()),
    })
}

fn failed(action: &'static str) -> impl FnOnce(StripeFailure) -> Error {
    move |failure| Error::Stripe { action, failure }
}

fn charge_error(action: &'static str, failure: StripeFailure) -> Error {
    match &failure {
        StripeFailure::Api(error)
            if error.kind != IDEMPOTENCY_ERROR
                && (400..500).contains(&error.status)
                && error.status != 409 =>
        {
            Error::Stripe { action, failure }
        }
        _ => Error::charge_outcome_unknown(action, failure),
    }
}

struct NewPayment<'a> {
    amount_cents: i64,
    currency: &'a str,
    account: &'a Account,
    description: &'a str,
    metadata: [(&'static str, String); 2],
}

impl NewPayment<'_> {
    fn form(self) -> Form {
        let mut form = Form::default();
        form.add("amount", self.amount_cents.to_string())
            .add("confirm", "true")
            .add("currency", self.currency)
            .add("customer", self.account.stripe_customer_id.as_str())
            .add("description", self.description);
        for (key, value) in self.metadata {
            form.add(key, value);
        }
        form.add("payment_method", self.account.payment_method_id.as_str())
            .add("off_session", "true");
        form
    }
}

#[derive(Clone)]
pub struct StripeGateway {
    client: Client,
}

impl StripeGateway {
    pub fn new(secret_key: impl Into<String>) -> Self {
        Self {
            client: Client::new(secret_key.into()),
        }
    }

    pub fn with_base_url(mut self, url: &str) -> Self {
        self.client.set_base_url(url);
        self
    }

    pub fn with_max_network_retries(mut self, retries: u32) -> Self {
        self.client.set_max_network_retries(retries);
        self
    }

    async fn confirm_payment(
        &self,
        action: &'static str,
        payment: NewPayment<'_>,
        idempotency_key: &str,
    ) -> Result<FeeResult, Error> {
        let intent: PaymentIntent = self
            .client
            .post(PAYMENT_INTENTS, &payment.form(), Some(idempotency_key))
            .await
            .map_err(|failure| charge_error(action, failure))?;
        if intent.status == PROCESSING {
            return Err(Error::charge_outcome_unknown(
                action,
                "payment is processing",
            ));
        }
        if intent.status != SUCCEEDED {
            return Err(Error::CardNeedsAnotherStep);
        }
        Ok(FeeResult {
            payment_intent_id: intent.id,
        })
    }
}

#[async_trait]
impl Gateway for StripeGateway {
    async fn create_customer(&self, host_id: Uuid) -> Result<String, Error> {
        let mut form = Form::default();
        form.add(METADATA_HOST_ID, host_id.to_string());
        let key = format!("host-customer-{host_id}");
        let created: Identified = self
            .client
            .post("/v1/customers", &form, Some(&key))
            .await
            .map_err(failed("stripe create customer"))?;
        Ok(created.id)
    }

    async fn create_setup_intent(&self, customer_id: &str) -> Result<String, Error> {
        let mut form = Form::default();
        form.add("customer", customer_id)
            .add("payment_method_types[0]", "card")
            .add("usage", "off_session");
        let created: CreatedSetupIntent = self
            .client
            .post("/v1/setup_intents", &form, None)
            .await
            .map_err(failed("stripe create setup intent"))?;
        Ok(created.client_secret)
    }

    async fn completed_setup(&self, setup_intent_id: &str) -> Result<CardSetup, Error> {
        const ACTION: &str = "stripe get setup intent";
        if matches!(setup_intent_id, "." | "..") {
            return Err(failed(ACTION)(StripeFailure::Transport(
                "invalid setup intent id".to_owned(),
            )));
        }
        let mut query = Form::default();
        query.add("expand[0]", "payment_method");
        let path = format!("/v1/setup_intents/{}", query_escape(setup_intent_id));
        let intent: SetupIntent = self
            .client
            .get(&path, &query)
            .await
            .map_err(failed(ACTION))?;
        let (Some(payment_method), Some(customer), SUCCEEDED) = (
            intent.payment_method,
            intent.customer,
            intent.status.as_str(),
        ) else {
            return Err(Error::SetupNotComplete);
        };
        let customer: Identified = expanded(ACTION, customer)?;
        let payment_method: PaymentMethod = expanded(ACTION, payment_method)?;
        let card = payment_method.card.unwrap_or_default();
        Ok(CardSetup {
            customer_id: customer.id,
            payment_method_id: payment_method.id,
            fingerprint: card.fingerprint,
            card: Card {
                brand: card.brand,
                last4: card.last4,
                exp_month: card.exp_month,
                exp_year: card.exp_year,
            },
        })
    }

    async fn detach_card(&self, payment_method_id: &str) -> Result<(), Error> {
        let path = format!(
            "/v1/payment_methods/{}/detach",
            query_escape(payment_method_id)
        );
        let detached: Result<Identified, StripeFailure> =
            self.client.post(&path, &Form::default(), None).await;
        match detached {
            Ok(_) => Ok(()),
            Err(StripeFailure::Api(error)) if error.code == ALREADY_GONE => Ok(()),
            Err(failure) => Err(failed("stripe detach card")(failure)),
        }
    }

    async fn charge_fee(
        &self,
        account: &Account,
        charge: &Charge,
        idempotency_key: &str,
    ) -> Result<FeeResult, Error> {
        let payment = NewPayment {
            amount_cents: charge.amount_cents,
            currency: &charge.currency,
            account,
            description: FEE_DESCRIPTION,
            metadata: [
                (METADATA_BOOKING_ID, charge.booking_id.to_string()),
                (METADATA_HOST_ID, charge.host_id.to_string()),
            ],
        };
        self.confirm_payment("stripe charge host fee", payment, idempotency_key)
            .await
    }

    async fn charge_once(
        &self,
        account: &Account,
        charge: &OneOffCharge,
        idempotency_key: &str,
    ) -> Result<FeeResult, Error> {
        let payment = NewPayment {
            amount_cents: charge.amount_cents,
            currency: &charge.currency,
            account,
            description: &charge.description,
            metadata: [
                (METADATA_HOST_ID, charge.host_id.to_string()),
                (METADATA_REFERENCE, charge.reference.clone()),
            ],
        };
        self.confirm_payment("stripe charge host", payment, idempotency_key)
            .await
    }

    async fn find_fee(
        &self,
        account: &Account,
        charge: &Charge,
    ) -> Result<Option<FeeResult>, Error> {
        const ACTION: &str = "stripe find host fee";
        let mut query = Form::default();
        query.add("limit", PAGE_LIMIT);
        if let Some(created_at) = charge.created_at {
            query.add(
                "created[gte]",
                (created_at - CLOCK_SLACK).timestamp().to_string(),
            );
        }
        query.add("customer", account.stripe_customer_id.as_str());
        let booking_id = charge.booking_id.to_string();
        loop {
            let page: PaymentIntentList = self
                .client
                .get(PAYMENT_INTENTS, &query)
                .await
                .map_err(failed(ACTION))?;
            let last_id = page.data.last().map(|intent| intent.id.clone());
            let mut ours = page
                .data
                .into_iter()
                .filter(|intent| intent.metadata.get(BOOKING_ID_KEY) == Some(&booking_id));
            let taken =
                ours.find(|intent| matches!(intent.status.as_str(), SUCCEEDED | PROCESSING));
            if taken
                .as_ref()
                .is_some_and(|intent| intent.status == PROCESSING)
            {
                return Err(Error::charge_outcome_unknown(
                    ACTION,
                    "payment is processing",
                ));
            }
            if let Some(intent) = taken {
                return Ok(Some(FeeResult {
                    payment_intent_id: intent.id,
                }));
            }
            if !page.has_more {
                return Ok(None);
            }
            let Some(last_id) = last_id else {
                return Err(failed(ACTION)(StripeFailure::Unreadable(
                    "an empty page said there are more".to_owned(),
                )));
            };
            query.set("starting_after", last_id);
        }
    }

    async fn refund(&self, payment_intent_id: &str, idempotency_key: &str) -> Result<(), Error> {
        let mut form = Form::default();
        form.add("payment_intent", payment_intent_id);
        let refunded: Result<Identified, StripeFailure> = self
            .client
            .post("/v1/refunds", &form, Some(idempotency_key))
            .await;
        match refunded {
            Ok(_) => Ok(()),
            Err(StripeFailure::Api(error)) if error.code == ALREADY_REFUNDED => Ok(()),
            Err(failure) => Err(failed("stripe refund host fee")(failure)),
        }
    }
}
