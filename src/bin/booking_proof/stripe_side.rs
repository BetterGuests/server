use anyhow::{Context, ensure};
use betterguests::stripe_api::{Client, Form};
use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use crate::sandbox::{CURRENCY, FAILING_BANK_ACCOUNT, STABLE_VERSION, bank_account, dollars, form};
use crate::{FEE, TOTAL};

const CHECKOUT_ADDRESS: &str = "https://checkout.stripe.com/";
const CHARGE: &str = "/payment_intent/latest_charge";
const MOST_CLOSING_TRIES: usize = 3;

pub struct StripeSide {
    client: Client,
    host_account: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Charged {
    pub intent: String,
    pub charge: String,
    pub transfer: String,
    pub fee: String,
    pub fee_cents: i64,
    pub held_at: DateTime<Utc>,
    pub charged_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Balance {
    pub pending: i64,
    pub available: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payout {
    pub id: String,
    pub cents: i64,
    pub status: String,
    pub failure_code: Option<String>,
}

pub enum Closed {
    Already,
    Page,
    Hold,
}

fn text<'a>(object: &'a Value, pointer: &str) -> anyhow::Result<&'a str> {
    object
        .pointer(pointer)
        .and_then(Value::as_str)
        .with_context(|| format!("Stripe's reply had no {pointer}"))
}

fn number(object: &Value, pointer: &str) -> anyhow::Result<i64> {
    object
        .pointer(pointer)
        .and_then(Value::as_i64)
        .with_context(|| format!("Stripe's reply had no {pointer}"))
}

fn moment(object: &Value, pointer: &str) -> anyhow::Result<DateTime<Utc>> {
    DateTime::from_timestamp(number(object, pointer)?, 0)
        .with_context(|| format!("{pointer} is not a time"))
}

fn expect_text(object: &Value, pointer: &str, wanted: &str) -> anyhow::Result<()> {
    let got = text(object, pointer)?;
    ensure!(got == wanted, "{pointer} is {got}, expected {wanted}");
    Ok(())
}

fn expect_cents(object: &Value, pointer: &str, wanted: i64) -> anyhow::Result<()> {
    let got = number(object, pointer)?;
    ensure!(
        got == wanted,
        "{pointer} is {}, expected {}",
        dollars(got),
        dollars(wanted)
    );
    Ok(())
}

fn rows(page: &Value) -> anyhow::Result<&Vec<Value>> {
    ensure!(page["has_more"] == false, "Stripe's list was cut short");
    page["data"]
        .as_array()
        .context("Stripe's reply had no list")
}

fn usd(balance: &Value, part: &str) -> anyhow::Result<i64> {
    balance[part]
        .as_array()
        .with_context(|| format!("the balance had no {part}"))?
        .iter()
        .filter(|row| row["currency"] == CURRENCY)
        .map(|row| number(row, "/amount"))
        .sum()
}

impl StripeSide {
    pub fn new(client: &Client, host_account: String) -> Self {
        Self {
            client: client.with_version(STABLE_VERSION),
            host_account,
        }
    }

    async fn checkout(&self, session_id: &str) -> anyhow::Result<Value> {
        let session: Value = self
            .client
            .get(
                &format!("/v1/checkout/sessions/{session_id}"),
                &form(&[
                    (
                        "expand[0]",
                        "payment_intent.latest_charge.balance_transaction",
                    ),
                    ("expand[1]", "payment_intent.latest_charge.application_fee"),
                    ("expand[2]", "payment_intent.latest_charge.transfer"),
                ]),
            )
            .await?;
        ensure!(
            session["livemode"] == false,
            "Stripe did not say this is a sandbox"
        );
        Ok(session)
    }

    async fn successful_captures(&self, intent: &str) -> anyhow::Result<usize> {
        let page: Value = self
            .client
            .get(
                "/v1/charges",
                &form(&[("payment_intent", intent), ("limit", "100")]),
            )
            .await?;
        Ok(rows(&page)?
            .iter()
            .filter(|charge| charge["captured"] == true)
            .count())
    }

    async fn transfers_of(&self, charge: &str) -> anyhow::Result<usize> {
        let page: Value = self
            .client
            .get(
                "/v1/transfers",
                &form(&[("destination", &self.host_account), ("limit", "100")]),
            )
            .await?;
        Ok(rows(&page)?
            .iter()
            .filter(|transfer| transfer["source_transaction"] == charge)
            .count())
    }

    pub async fn payouts_of(&self, booking_id: Uuid) -> anyhow::Result<Vec<Payout>> {
        let page: Value = self
            .client
            .for_account(&self.host_account)
            .get("/v1/payouts", &form(&[("limit", "100")]))
            .await?;
        let booking_id = booking_id.to_string();
        rows(&page)?
            .iter()
            .filter(|payout| payout["metadata"]["booking_id"] == booking_id)
            .map(|payout| {
                expect_text(payout, "/currency", CURRENCY)?;
                Ok(Payout {
                    id: text(payout, "/id")?.to_owned(),
                    cents: number(payout, "/amount")?,
                    status: text(payout, "/status")?.to_owned(),
                    failure_code: payout["failure_code"].as_str().map(str::to_owned),
                })
            })
            .collect()
    }

    fn banks_path(&self) -> String {
        format!("/v1/accounts/{}/external_accounts", self.host_account)
    }

    pub async fn use_a_failing_bank(&self) -> anyhow::Result<String> {
        let mut bank = bank_account(FAILING_BANK_ACCOUNT);
        bank.add("default_for_currency", "true");
        let added: Value = self.client.post(&self.banks_path(), &bank, None).await?;
        ensure!(
            added["default_for_currency"] == true,
            "the failing bank is not the host's main bank"
        );
        Ok(text(&added, "/id")?.to_owned())
    }

    pub async fn go_back_to_the_other_bank(&self, failing: &str) -> anyhow::Result<()> {
        let page: Value = self
            .client
            .get(&self.banks_path(), &form(&[("limit", "100")]))
            .await?;
        let working = rows(&page)?
            .iter()
            .find(|bank| bank["id"] != failing)
            .context("the host has no other bank")?;
        let path = format!("{}/{}", self.banks_path(), text(working, "/id")?);
        let changed: Value = self
            .client
            .post(&path, &form(&[("default_for_currency", "true")]), None)
            .await?;
        ensure!(
            changed["default_for_currency"] == true,
            "the working bank is not the host's main bank"
        );
        Ok(())
    }

    pub async fn open_page(&self, session_id: &str, address: &str) -> anyhow::Result<String> {
        ensure!(
            address.starts_with(CHECKOUT_ADDRESS),
            "the address is not on Stripe's page"
        );
        let session = self.checkout(session_id).await?;
        expect_text(&session, "/status", "open")?;
        expect_cents(&session, "/amount_total", TOTAL)?;
        Ok(format!("{session_id} for {}", dollars(TOTAL)))
    }

    pub async fn page_closed_unpaid(&self, session_id: &str) -> anyhow::Result<String> {
        let session = self.checkout(session_id).await?;
        expect_text(&session, "/status", "expired")?;
        expect_text(&session, "/payment_status", "unpaid")?;
        if !session["payment_intent"].is_null() {
            expect_cents(&session, "/payment_intent/amount_received", 0)?;
        }
        Ok(format!("{session_id}, charged {}", dollars(0)))
    }

    pub async fn intent_of(&self, session_id: &str) -> anyhow::Result<String> {
        let session = self.checkout(session_id).await?;
        Ok(text(&session, "/payment_intent/id")?.to_owned())
    }

    pub async fn held_at(&self, session_id: &str) -> anyhow::Result<DateTime<Utc>> {
        let session = self.checkout(session_id).await?;
        moment(&session, &format!("{CHARGE}/created"))
    }

    pub async fn held(&self, session_id: &str) -> anyhow::Result<String> {
        let session = self.checkout(session_id).await?;
        expect_text(&session, "/status", "complete")?;
        expect_text(&session, "/payment_intent/status", "requires_capture")?;
        expect_cents(&session, "/payment_intent/amount_capturable", TOTAL)?;
        expect_cents(&session, "/payment_intent/amount_received", 0)?;
        expect_cents(&session, "/payment_intent/application_fee_amount", FEE)?;
        expect_text(
            &session,
            "/payment_intent/transfer_data/destination",
            &self.host_account,
        )?;
        let intent = text(&session, "/payment_intent/id")?;
        let captures = self.successful_captures(intent).await?;
        ensure!(captures == 0, "{intent} was already charged");
        Ok(format!(
            "{intent}, held {}, charged {}",
            dollars(TOTAL),
            dollars(0)
        ))
    }

    pub async fn released(&self, session_id: &str) -> anyhow::Result<String> {
        let session = self.checkout(session_id).await?;
        expect_text(&session, "/payment_intent/status", "canceled")?;
        expect_cents(&session, "/payment_intent/amount_capturable", 0)?;
        expect_cents(&session, "/payment_intent/amount_received", 0)?;
        let intent = text(&session, "/payment_intent/id")?;
        let captures = self.successful_captures(intent).await?;
        ensure!(captures == 0, "{intent} was charged");
        Ok(format!("{intent} canceled, charged {}", dollars(0)))
    }

    pub async fn charged_once(&self, session_id: &str) -> anyhow::Result<Charged> {
        let session = self.checkout(session_id).await?;
        expect_text(&session, "/payment_intent/status", "succeeded")?;
        expect_cents(&session, "/payment_intent/amount_received", TOTAL)?;
        expect_cents(&session, &format!("{CHARGE}/amount_captured"), TOTAL)?;
        expect_cents(&session, &format!("{CHARGE}/amount_refunded"), 0)?;
        expect_cents(&session, &format!("{CHARGE}/transfer/amount"), TOTAL)?;
        expect_text(
            &session,
            &format!("{CHARGE}/transfer/destination"),
            &self.host_account,
        )?;
        let intent = text(&session, "/payment_intent/id")?.to_owned();
        let captures = self.successful_captures(&intent).await?;
        ensure!(captures == 1, "{intent} was charged {captures} times");
        let charge = text(&session, &format!("{CHARGE}/id"))?.to_owned();
        let transfers = self.transfers_of(&charge).await?;
        ensure!(
            transfers == 1,
            "the host was sent {transfers} transfers, expected 1"
        );
        Ok(Charged {
            intent,
            charge,
            transfer: text(&session, &format!("{CHARGE}/transfer/id"))?.to_owned(),
            fee: text(&session, &format!("{CHARGE}/application_fee/id"))?.to_owned(),
            fee_cents: number(&session, &format!("{CHARGE}/application_fee/amount"))?,
            held_at: moment(&session, &format!("{CHARGE}/created"))?,
            charged_at: moment(&session, &format!("{CHARGE}/balance_transaction/created"))?,
        })
    }

    pub async fn host_balance(&self) -> anyhow::Result<Balance> {
        let balance: Value = self
            .client
            .for_account(&self.host_account)
            .get("/v1/balance", &Form::default())
            .await?;
        Ok(Balance {
            pending: usd(&balance, "pending")?,
            available: usd(&balance, "available")?,
        })
    }

    pub async fn cancel_hold(&self, intent: &str) -> anyhow::Result<()> {
        let cancelled: Value = self
            .client
            .post(
                &format!("/v1/payment_intents/{intent}/cancel"),
                &Form::default(),
                None,
            )
            .await?;
        expect_text(&cancelled, "/status", "canceled")
    }

    async fn end_page(&self, session_id: &str) -> anyhow::Result<()> {
        let ended: Value = self
            .client
            .post(
                &format!("/v1/checkout/sessions/{session_id}/expire"),
                &Form::default(),
                None,
            )
            .await?;
        expect_text(&ended, "/status", "expired")
    }

    async fn close_what_is_open(&self, session_id: &str) -> anyhow::Result<Closed> {
        let session = self.checkout(session_id).await?;
        if session["status"] == "open" {
            self.end_page(session_id).await?;
            return Ok(Closed::Page);
        }
        if session["payment_intent"]["status"] == "requires_capture" {
            self.cancel_hold(text(&session, "/payment_intent/id")?)
                .await?;
            return Ok(Closed::Hold);
        }
        Ok(Closed::Already)
    }

    pub async fn close(&self, session_id: &str) -> anyhow::Result<Closed> {
        for _ in 1..MOST_CLOSING_TRIES {
            if let Ok(closed) = self.close_what_is_open(session_id).await {
                return Ok(closed);
            }
        }
        self.close_what_is_open(session_id)
            .await
            .with_context(|| format!("{session_id} may still be open"))
    }
}
