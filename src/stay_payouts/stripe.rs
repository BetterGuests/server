use chrono::TimeDelta;
use serde_json::Value;
use uuid::Uuid;

use super::steps::Seen;
use super::store::Claim;
use super::{Error, WaitingFor};
use crate::guest_payments::{booking_of, required, text, unreadable, within};
use crate::stripe_api::{Client, Form, StripeFailure, query_escape};

const API_VERSION: &str = "2026-12-16.endive";
const PAYOUTS: &str = "/v1/payouts";
const CURRENCY: &str = "usd";
const PAGE_SIZE: &str = "100";
const MOST_PAGES: usize = 20;
const CLOCK_DIFFERENCE: TimeDelta = TimeDelta::hours(1);
const DEFINITE_REFUSALS: [u16; 2] = [400, 402];
const KEY_USED_FOR_ANOTHER_REQUEST: &str = "idempotency_error";
const NOT_ENOUGH_MONEY: &str = "balance_insufficient";
const BANK_REFUSED_BEFORE: &str = "errored";
const STOPPED_BY_HAND: &str = "canceled";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Money {
    Ready { bank_id: String },
    NotYet(WaitingFor),
}

#[derive(Clone)]
pub struct StripeGateway {
    client: Client,
}

pub fn definite_refusal(error: &Error) -> Option<WaitingFor> {
    let Error::Stripe {
        failure: StripeFailure::Api(refusal),
        ..
    } = error
    else {
        return None;
    };
    if !DEFINITE_REFUSALS.contains(&refusal.status)
        || refusal.kind == KEY_USED_FOR_ANOTHER_REQUEST
        || refusal.code == KEY_USED_FOR_ANOTHER_REQUEST
    {
        return None;
    }
    Some(if refusal.code == NOT_ENOUGH_MONEY {
        WaitingFor::Shortfall
    } else {
        WaitingFor::Stripe
    })
}

fn rows<'a>(action: &'static str, page: &'a Value) -> Result<&'a Vec<Value>, Error> {
    page["data"]
        .as_array()
        .ok_or_else(|| unreadable(action, "the reply had no list"))
}

fn whole_list<'a>(action: &'static str, page: &'a Value) -> Result<&'a Vec<Value>, Error> {
    if page["has_more"] != false {
        return Err(unreadable(action, "the list was cut short"));
    }
    rows(action, page)
}

fn cents(action: &'static str, object: &Value, field: &str) -> Result<i64, Error> {
    object[field]
        .as_i64()
        .ok_or_else(|| unreadable(action, &format!("the reply had no {field}")))
}

fn live(payout: &Value, claim: &Claim) -> Seen {
    let odd = |problem: &str| Seen::Odd {
        problem: format!("{problem}: {}", text(payout, "id")),
    };
    if !payout["reversed_by"].is_null() || !payout["original_payout"].is_null() {
        return odd("Stripe took a payout back");
    }
    if payout["amount"].as_i64() != Some(claim.amount_cents) || payout["currency"] != CURRENCY {
        return odd("a payout for this stay has the wrong amount");
    }
    Seen::Live {
        payout_id: text(payout, "id"),
        reached_the_bank: payout["status"] == "paid",
    }
}

fn dead(payout: &Value) -> Seen {
    let stopped_by_hand = payout["status"] == STOPPED_BY_HAND;
    Seen::Dead {
        payout_id: text(payout, "id"),
        bank_id: if stopped_by_hand {
            String::new()
        } else {
            text(payout, "destination")
        },
        code: if stopped_by_hand {
            STOPPED_BY_HAND.to_owned()
        } else {
            text(payout, "failure_code")
        },
    }
}

pub fn seen_in(payouts: &[Value], claim: &Claim) -> Seen {
    let status = |payout: &Value| text(payout, "status");
    if let Some(strange) = payouts.iter().find(|payout| {
        !matches!(
            status(payout).as_str(),
            "pending" | "in_transit" | "paid" | "failed" | "canceled"
        )
    }) {
        return Seen::Odd {
            problem: format!("Stripe shows a payout as {:?}", status(strange)),
        };
    }
    let is_dead = |payout: &&Value| matches!(status(payout).as_str(), "failed" | "canceled");
    let alive: Vec<&Value> = payouts.iter().filter(|payout| !is_dead(payout)).collect();
    match alive.as_slice() {
        [] => {}
        [payout] => return live(payout, claim),
        _ => {
            return Seen::Odd {
                problem: format!("Stripe shows {} payouts for one stay", alive.len()),
            };
        }
    }
    payouts
        .iter()
        .filter(is_dead)
        .max_by_key(|payout| payout["created"].as_i64())
        .filter(|payout| Some(text(payout, "id")) != claim.failed_payout_id)
        .map_or(Seen::Nothing, dead)
}

fn guest_money(intent: &Value, claim: &Claim, booking_id: Uuid) -> Result<GuestMoney, Error> {
    const ACTION: &str = "read the guest's charge";
    if booking_of(intent) != Some(booking_id) {
        return Err(unreadable(ACTION, "the payment is for another booking"));
    }
    if intent["status"] != "succeeded" {
        return Err(unreadable(ACTION, "the payment is not charged"));
    }
    let charge = &intent["latest_charge"];
    let transfer = &charge["transfer"];
    if text(transfer, "destination") != claim.account_id {
        return Err(unreadable(ACTION, "the money went to another account"));
    }
    if charge["disputed"] != false {
        return Ok(GuestMoney::Held(WaitingFor::Dispute));
    }
    let untouched = cents(ACTION, charge, "amount_refunded")? == 0
        && cents(ACTION, transfer, "amount_reversed")? == 0;
    if !untouched {
        return Ok(GuestMoney::Held(WaitingFor::Refund));
    }
    Ok(GuestMoney::Arrived {
        host_payment: required(ACTION, transfer, "destination_payment")?,
    })
}

enum GuestMoney {
    Arrived { host_payment: String },
    Held(WaitingFor),
}

impl StripeGateway {
    pub fn new(client: &Client) -> Self {
        Self {
            client: client.with_version(API_VERSION),
        }
    }

    pub async fn payout_for(&self, booking_id: Uuid, claim: &Claim) -> Result<Seen, Error> {
        const ACTION: &str = "look up payout";
        let host = self.client.for_account(&claim.account_id);
        if let Some(payout_id) = &claim.payout_id {
            let path = format!("{PAYOUTS}/{}", query_escape(payout_id));
            let payout: Value = within(ACTION, host.get(&path, &Form::default())).await?;
            if booking_of(&payout) != Some(booking_id) {
                return Err(unreadable(ACTION, "the payout is for another stay"));
            }
            return Ok(seen_in(&[payout], claim));
        }
        let since = claim
            .guest_paid_at
            .ok_or_else(|| Error::Other("a payout is owed for an unpaid stay".to_owned()))?
            - CLOCK_DIFFERENCE;
        let mut found = Vec::new();
        let mut after = None;
        for _ in 0..MOST_PAGES {
            let mut query = Form::default();
            query
                .add("limit", PAGE_SIZE)
                .add("created[gte]", since.timestamp().to_string());
            if let Some(after) = &after {
                query.add("starting_after", String::clone(after));
            }
            let page: Value = within(ACTION, host.get(PAYOUTS, &query)).await?;
            let payouts = rows(ACTION, &page)?;
            found.extend(
                payouts
                    .iter()
                    .filter(|payout| booking_of(payout) == Some(booking_id))
                    .cloned(),
            );
            if page["has_more"] == false {
                return Ok(seen_in(&found, claim));
            }
            let last = payouts
                .last()
                .ok_or_else(|| unreadable(ACTION, "the list was cut short"))?;
            after = Some(required(ACTION, last, "id")?);
        }
        Err(Error::Other(
            "the host has too many payouts to look through".to_owned(),
        ))
    }

    pub async fn money_for(&self, booking_id: Uuid, claim: &Claim) -> Result<Money, Error> {
        let host_payment = match self.guest_money(booking_id, claim).await? {
            GuestMoney::Held(reason) => return Ok(Money::NotYet(reason)),
            GuestMoney::Arrived { host_payment } => host_payment,
        };
        let (cleared, available, bank_id) = tokio::try_join!(
            self.has_cleared(&host_payment, claim),
            self.available(claim),
            self.usable_bank(claim),
        )?;
        Ok(match bank_id {
            _ if !cleared => Money::NotYet(WaitingFor::Clearing),
            _ if available < claim.amount_cents => Money::NotYet(WaitingFor::Shortfall),
            None => Money::NotYet(WaitingFor::Bank),
            Some(bank_id) => Money::Ready { bank_id },
        })
    }

    async fn guest_money(&self, booking_id: Uuid, claim: &Claim) -> Result<GuestMoney, Error> {
        let intent_id = claim
            .intent_id
            .as_deref()
            .ok_or_else(|| Error::Other("a paid stay has no payment at Stripe".to_owned()))?;
        let mut query = Form::default();
        query.add("expand[0]", "latest_charge.transfer");
        let path = format!("/v1/payment_intents/{}", query_escape(intent_id));
        let intent: Value =
            within("read the guest's charge", self.client.get(&path, &query)).await?;
        guest_money(&intent, claim, booking_id)
    }

    async fn has_cleared(&self, host_payment: &str, claim: &Claim) -> Result<bool, Error> {
        const ACTION: &str = "read whether the money has cleared";
        let mut query = Form::default();
        query.add("source", host_payment).add("limit", PAGE_SIZE);
        let page: Value = within(
            ACTION,
            self.client
                .for_account(&claim.account_id)
                .get("/v1/balance_transactions", &query),
        )
        .await?;
        let entries = whole_list(ACTION, &page)?;
        if entries.is_empty() {
            return Ok(false);
        }
        let mut arrived = 0;
        for entry in entries {
            arrived += cents(ACTION, entry, "net")?;
        }
        if arrived != claim.amount_cents {
            return Err(Error::Other(format!(
                "Stripe holds {arrived} cents for this stay, but the host is owed {}",
                claim.amount_cents
            )));
        }
        Ok(entries.iter().all(|entry| entry["status"] == "available"))
    }

    async fn available(&self, claim: &Claim) -> Result<i64, Error> {
        const ACTION: &str = "read the host's balance";
        let balance: Value = within(
            ACTION,
            self.client
                .for_account(&claim.account_id)
                .get("/v1/balance", &Form::default()),
        )
        .await?;
        balance["available"]
            .as_array()
            .ok_or_else(|| unreadable(ACTION, "the reply had no available balance"))?
            .iter()
            .filter(|part| part["currency"] == CURRENCY)
            .map(|part| cents(ACTION, part, "amount"))
            .sum()
    }

    async fn usable_bank(&self, claim: &Claim) -> Result<Option<String>, Error> {
        const ACTION: &str = "read the host's bank account";
        let path = format!(
            "/v1/accounts/{}/external_accounts",
            query_escape(&claim.account_id)
        );
        let mut query = Form::default();
        query.add("limit", PAGE_SIZE);
        let page: Value = within(ACTION, self.client.get(&path, &query)).await?;
        let bank = whole_list(ACTION, &page)?
            .iter()
            .find(|bank| bank["default_for_currency"] == true && bank["currency"] == CURRENCY);
        let Some(bank) = bank else {
            return Ok(None);
        };
        let bank_id = required(ACTION, bank, "id")?;
        let refused_before = bank["status"] == BANK_REFUSED_BEFORE
            || claim.failed_bank_id.as_ref() == Some(&bank_id);
        Ok((!refused_before).then_some(bank_id))
    }

    pub async fn send(&self, booking_id: Uuid, claim: &Claim, key: &str) -> Result<String, Error> {
        const ACTION: &str = "send payout";
        let mut form = Form::default();
        form.add("amount", claim.amount_cents.to_string())
            .add("currency", CURRENCY)
            .add("metadata[booking_id]", booking_id.to_string());
        let payout: Value = within(
            ACTION,
            self.client
                .for_account(&claim.account_id)
                .post(PAYOUTS, &form, Some(key)),
        )
        .await?;
        if booking_of(&payout) != Some(booking_id) {
            return Err(unreadable(ACTION, "the payout is for another stay"));
        }
        required(ACTION, &payout, "id")
    }
}
