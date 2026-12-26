use std::collections::{HashMap, HashSet, VecDeque};

use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

use super::fakes::{FEE_CENTS, STAY_CENTS, World, refusal};
use crate::stripe_api::fake_stripe::{Answer, Received, reply};

const HOST_SHARE: i64 = STAY_CENTS - FEE_CENTS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayoutAnswer {
    LostAfterItWasMade,
    LostBeforeItWasMade,
    BalanceTooLow,
    AccountPaused,
}

#[derive(Debug, Clone)]
pub struct Payout {
    pub id: String,
    pub booking_id: String,
    pub amount: i64,
    pub status: &'static str,
    pub bank_id: String,
    pub account_id: String,
    key: String,
    created: i64,
}

pub struct HostMoney {
    pub payouts: Vec<Payout>,
    pub answers: VecDeque<PayoutAnswer>,
    pub uncleared: HashSet<Uuid>,
    pub taken_from_balance: i64,
    pub bank_id: &'static str,
    pub bank_status: &'static str,
    pub disputed: bool,
    pub refunded: i64,
    pub reversed: i64,
    pub account_active: bool,
    pub page_size: usize,
}

impl Default for HostMoney {
    fn default() -> Self {
        Self {
            payouts: Vec::new(),
            answers: VecDeque::new(),
            uncleared: HashSet::new(),
            taken_from_balance: 0,
            bank_id: "ba_first",
            bank_status: "new",
            disputed: false,
            refunded: 0,
            reversed: 0,
            account_active: true,
            page_size: 100,
        }
    }
}

impl HostMoney {
    pub fn forget_keys(&mut self) {
        for payout in &mut self.payouts {
            payout.key.clear();
        }
    }

    pub fn move_payout(&mut self, booking_id: Uuid, status: &'static str) {
        self.payouts
            .iter_mut()
            .rfind(|payout| payout.booking_id == booking_id.to_string())
            .expect("a payout for the stay")
            .status = status;
    }

    pub fn add_payout(&mut self, booking_id: Uuid, account_id: &str, status: &'static str) {
        self.make(booking_id.to_string(), HOST_SHARE, account_id, "", status);
    }

    fn make(
        &mut self,
        booking_id: String,
        amount: i64,
        account_id: &str,
        key: &str,
        status: &'static str,
    ) -> Value {
        let payout = Payout {
            id: format!("po_{}", Uuid::new_v4().simple()),
            booking_id,
            amount,
            status,
            bank_id: self.bank_id.to_owned(),
            account_id: account_id.to_owned(),
            key: key.to_owned(),
            created: Utc::now().timestamp() + self.payouts.len() as i64,
        };
        let shown = shown(&payout);
        self.payouts.push(payout);
        shown
    }
}

fn shown(payout: &Payout) -> Value {
    json!({
        "id": payout.id,
        "amount": payout.amount,
        "currency": "usd",
        "status": payout.status,
        "destination": payout.bank_id,
        "failure_code": (payout.status == "failed").then_some("no_account"),
        "metadata": { "booking_id": payout.booking_id },
        "original_payout": null,
        "reversed_by": null,
        "created": payout.created
    })
}

fn form(text: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(text.as_bytes())
        .into_owned()
        .collect()
}

fn list(rows: Vec<Value>, has_more: bool) -> Answer {
    reply(
        200,
        json!({ "object": "list", "data": rows, "has_more": has_more }).to_string(),
    )
}

fn no(status: u16, code: &str) -> Answer {
    let (status, body) = refusal(status, code);
    reply(status, body)
}

impl World {
    fn host_available(&self) -> i64 {
        let cleared = self
            .intents
            .values()
            .filter(|intent| intent.status == "succeeded")
            .filter(|intent| {
                !self
                    .host
                    .uncleared
                    .contains(&intent.booking_id.parse().unwrap())
            })
            .count() as i64;
        let sent: i64 = self
            .host
            .payouts
            .iter()
            .filter(|payout| !matches!(payout.status, "failed" | "canceled"))
            .map(|payout| payout.amount)
            .sum();
        cleared * HOST_SHARE - sent - self.host.taken_from_balance
    }

    fn intent_with_transfer(&self, id: &str) -> Answer {
        let Some(intent) = self.intents.get(id) else {
            return no(404, "resource_missing");
        };
        let suffix = id.trim_start_matches("pi_");
        let session = &self.sessions[&format!("cs_{suffix}")];
        reply(
            200,
            json!({
                "id": id,
                "status": intent.status,
                "metadata": { "booking_id": intent.booking_id },
                "latest_charge": {
                    "id": format!("ch_{suffix}"),
                    "disputed": self.host.disputed,
                    "amount_refunded": self.host.refunded,
                    "transfer": {
                        "id": format!("tr_{suffix}"),
                        "destination": session.form["payment_intent_data[transfer_data][destination]"],
                        "destination_payment": format!("py_{suffix}"),
                        "amount_reversed": self.host.reversed
                    }
                }
            })
            .to_string(),
        )
    }

    fn arrived_money(&self, source: &str) -> Answer {
        let intent = &self.intents[&source.replace("py_", "pi_")];
        let uncleared = self
            .host
            .uncleared
            .contains(&intent.booking_id.parse().unwrap());
        let status = if uncleared { "pending" } else { "available" };
        list(
            vec![json!({ "net": HOST_SHARE, "currency": "usd", "status": status })],
            false,
        )
    }

    fn payout_page(&self, account_id: &str, query: &HashMap<String, String>) -> Answer {
        let newest_first: Vec<&Payout> = self
            .host
            .payouts
            .iter()
            .rev()
            .filter(|payout| payout.account_id == account_id)
            .collect();
        let start = query.get("starting_after").map_or(0, |after| {
            1 + newest_first
                .iter()
                .position(|payout| payout.id == *after)
                .unwrap()
        });
        let rest = &newest_first[start..];
        let page = rest
            .iter()
            .take(self.host.page_size)
            .map(|payout| shown(payout))
            .collect();
        list(page, rest.len() > self.host.page_size)
    }

    fn make_payout(&mut self, request: &Received) -> Answer {
        let key = request.header("idempotency-key");
        if let Some(made) = self
            .host
            .payouts
            .iter()
            .find(|payout| !payout.key.is_empty() && payout.key == key)
        {
            return reply(200, shown(made).to_string());
        }
        let sent = form(&request.body);
        let amount: i64 = sent["amount"].parse().unwrap();
        let answer = self.host.answers.pop_front();
        match answer {
            Some(PayoutAnswer::LostBeforeItWasMade) => return Answer::Drop,
            Some(PayoutAnswer::BalanceTooLow) => return no(400, "balance_insufficient"),
            Some(PayoutAnswer::AccountPaused) => {
                self.host.account_active = false;
                return no(400, "payouts_not_allowed");
            }
            Some(PayoutAnswer::LostAfterItWasMade) | None => {}
        }
        if self.host_available() < amount {
            return no(400, "balance_insufficient");
        }
        let made = self.host.make(
            sent["metadata[booking_id]"].clone(),
            amount,
            request.header("stripe-account"),
            key,
            "pending",
        );
        match answer {
            Some(_) => Answer::Drop,
            None => reply(200, made.to_string()),
        }
    }

    fn account(&self, account_id: &str) -> Answer {
        let status = if self.host.account_active {
            "active"
        } else {
            "restricted"
        };
        reply(
            200,
            json!({
                "id": account_id,
                "closed": false,
                "configuration": { "recipient": { "capabilities": { "stripe_balance": {
                    "stripe_transfers": { "status": status },
                    "payouts": { "status": status }
                } } } },
                "requirements": { "entries": [] }
            })
            .to_string(),
        )
    }

    pub(super) fn host_side(&mut self, request: &Received) -> Option<Answer> {
        let (path, query) = request
            .target
            .split_once('?')
            .unwrap_or((&request.target, ""));
        let account_id = request.header("stripe-account");
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        Some(match (request.method.as_str(), parts.as_slice()) {
            ("GET", ["v1", "payouts"]) => self.payout_page(account_id, &form(query)),
            ("GET", ["v1", "payouts", id]) => {
                let found = self
                    .host
                    .payouts
                    .iter()
                    .find(|payout| payout.id == *id && payout.account_id == account_id);
                found.map_or_else(
                    || no(404, "resource_missing"),
                    |payout| reply(200, shown(payout).to_string()),
                )
            }
            ("POST", ["v1", "payouts"]) => self.make_payout(request),
            ("GET", ["v1", "balance_transactions"]) => self.arrived_money(&form(query)["source"]),
            ("GET", ["v1", "balance"]) => reply(
                200,
                json!({ "available": [{ "currency": "usd", "amount": self.host_available() }] })
                    .to_string(),
            ),
            ("GET", ["v1", "accounts", _, "external_accounts"]) => {
                let bank = json!({
                    "id": self.host.bank_id,
                    "currency": "usd",
                    "default_for_currency": true,
                    "status": self.host.bank_status
                });
                let banks = if self.host.bank_id.is_empty() {
                    Vec::new()
                } else {
                    vec![bank]
                };
                list(banks, false)
            }
            ("GET", ["v1", "payment_intents", id]) if query.contains("latest_charge.transfer") => {
                self.intent_with_transfer(id)
            }
            ("GET", ["v2", "core", "accounts", id]) => self.account(id),
            ("POST", ["v2", "core", "account_links"]) => {
                let sent: Value = serde_json::from_str(&request.body).unwrap();
                let kind = sent["use_case"]["type"].as_str().unwrap();
                reply(
                    200,
                    json!({ "url": format!("https://connect.stripe.com/{kind}") }).to_string(),
                )
            }
            ("GET", ["v1", "balance_settings"]) => reply(
                200,
                json!({ "payments": { "payouts": { "schedule": { "interval": "manual" } } } })
                    .to_string(),
            ),
            _ => return None,
        })
    }
}
