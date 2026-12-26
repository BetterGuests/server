use serde_json::{Value, json};
use uuid::Uuid;

use super::{AccountState, Error, TRANSFERS_CLOSED};
use crate::stripe_api::{Client, Form, StripeFailure, query_escape};

const API_VERSION: &str = "2026-12-16.endive";
const ACCOUNTS: &str = "/v2/core/accounts";
const ACCOUNT_LINKS: &str = "/v2/core/account_links";
const BALANCE_SETTINGS: &str = "/v1/balance_settings";
const PAYOUT_INTERVAL: &str = "/payments/payouts/schedule/interval";
const TRANSFERS_STATUS: &str =
    "/configuration/recipient/capabilities/stripe_balance/stripe_transfers/status";
const PAYOUTS_STATUS: &str = "/configuration/recipient/capabilities/stripe_balance/payouts/status";
const BUSINESS_DESCRIPTION: &str = "Short stays booked on Better Guests";
const MANUAL: &str = "manual";

#[derive(Clone)]
pub struct StripeGateway {
    client: Client,
}

fn failed(action: &'static str) -> impl FnOnce(StripeFailure) -> Error {
    move |failure| Error::Stripe { action, failure }
}

fn required_text(action: &'static str, reply: &Value, field: &str) -> Result<String, Error> {
    reply[field]
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            failed(action)(StripeFailure::Unreadable(format!(
                "the reply had no {field}"
            )))
        })
}

fn pays_manually(settings: &Value) -> bool {
    settings.pointer(PAYOUT_INTERVAL).and_then(Value::as_str) == Some(MANUAL)
}

fn waits_for_the_host(requirement: &Value) -> bool {
    requirement["awaiting_action_from"] != "stripe"
        && requirement["minimum_deadline"]["status"] != "eventually_due"
}

fn state_of(account: &Value) -> AccountState {
    let status = |pointer: &str| {
        account
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let closed = account["closed"] == true;
    AccountState {
        transfers_status: if closed {
            TRANSFERS_CLOSED.to_owned()
        } else {
            status(TRANSFERS_STATUS)
        },
        payouts_status: status(PAYOUTS_STATUS),
        details_needed: account["requirements"]["entries"]
            .as_array()
            .is_some_and(|entries| entries.iter().any(waits_for_the_host)),
    }
}

impl StripeGateway {
    pub fn new(client: &Client) -> Self {
        Self {
            client: client.with_version(API_VERSION),
        }
    }

    pub async fn create_account(
        &self,
        host_id: Uuid,
        email: &str,
        creation_key: Uuid,
    ) -> Result<String, Error> {
        const ACTION: &str = "create Stripe account";
        let body = json!({
            "contact_email": email,
            "dashboard": "express",
            "defaults": {
                "currency": "usd",
                "profile": { "product_description": BUSINESS_DESCRIPTION },
                "responsibilities": {
                    "fees_collector": "application",
                    "losses_collector": "application"
                }
            },
            "identity": { "country": "us" },
            "configuration": {
                "recipient": {
                    "capabilities": {
                        "stripe_balance": { "stripe_transfers": { "requested": true } }
                    }
                }
            },
            "metadata": { "host_id": host_id.to_string() }
        });
        let key = format!("host-payout-account-{creation_key}");
        let account: Value = self
            .client
            .post_json(ACCOUNTS, &body, Some(&key))
            .await
            .map_err(failed(ACTION))?;
        required_text(ACTION, &account, "id")
    }

    pub async fn sign_up_link(&self, account_id: &str, page_url: &str) -> Result<String, Error> {
        const ACTION: &str = "create Stripe sign-up link";
        let body = json!({
            "account": account_id,
            "use_case": {
                "type": "account_onboarding",
                "account_onboarding": {
                    "collection_options": { "fields": "eventually_due" },
                    "return_url": page_url,
                    "refresh_url": page_url
                }
            }
        });
        let link: Value = self
            .client
            .post_json(ACCOUNT_LINKS, &body, None)
            .await
            .map_err(failed(ACTION))?;
        required_text(ACTION, &link, "url")
    }

    pub async fn dashboard_link(&self, account_id: &str, page_url: &str) -> Result<String, Error> {
        const ACTION: &str = "create Stripe dashboard link";
        let body = json!({
            "account": account_id,
            "use_case": {
                "type": "account_dashboard",
                "account_dashboard": { "refresh_url": page_url }
            }
        });
        let link: Value = self
            .client
            .post_json(ACCOUNT_LINKS, &body, None)
            .await
            .map_err(failed(ACTION))?;
        required_text(ACTION, &link, "url")
    }

    pub async fn account_state(&self, account_id: &str) -> Result<AccountState, Error> {
        const ACTION: &str = "read Stripe account";
        let mut query = Form::default();
        query
            .add("include[0]", "configuration.recipient")
            .add("include[1]", "requirements");
        let path = format!("{ACCOUNTS}/{}", query_escape(account_id));
        let account: Value = self
            .client
            .get(&path, &query)
            .await
            .map_err(failed(ACTION))?;
        if required_text(ACTION, &account, "id")? != account_id {
            return Err(failed(ACTION)(StripeFailure::Unreadable(
                "the reply was about another account".to_owned(),
            )));
        }
        Ok(state_of(&account))
    }

    pub async fn ensure_manual_payouts(&self, account_id: &str) -> Result<(), Error> {
        const ACTION: &str = "set manual payouts";
        let account = self.client.for_account(account_id);
        let current: Value = account
            .get(BALANCE_SETTINGS, &Form::default())
            .await
            .map_err(failed(ACTION))?;
        if pays_manually(&current) {
            return Ok(());
        }
        let mut form = Form::default();
        form.add("payments[payouts][schedule][interval]", MANUAL);
        let changed: Value = account
            .post(BALANCE_SETTINGS, &form, None)
            .await
            .map_err(failed(ACTION))?;
        if pays_manually(&changed) {
            return Ok(());
        }
        Err(failed(ACTION)(StripeFailure::Unreadable(
            "the reply did not say payouts are manual".to_owned(),
        )))
    }
}
