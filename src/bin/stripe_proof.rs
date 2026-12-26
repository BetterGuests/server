mod sandbox;

use std::process::ExitCode;
use std::time::Duration;

use betterguests::fees::host_booking_fee;
use betterguests::stripe_api::{Client, Form, StripeFailure};
use serde_json::{Value, json};
use uuid::Uuid;

use sandbox::{
    ACCOUNTS, CURRENCY, FAILING_BANK_ACCOUNT, FAILING_BANK_CODE, STABLE_VERSION,
    WORKING_BANK_ACCOUNT, bank_account, dollars, express_host, form, scripted_host,
};

const KEY_VARIABLE: &str = "STRIPE_SANDBOX_SECRET_KEY";
const SANDBOX_PREFIXES: [&str; 2] = ["sk_test_", "rk_test_"];
const PREVIEW_VERSION: &str = "2026-12-16.preview";

const TOTAL: i64 = 100_000;
const HALF: i64 = TOTAL / 2;
const FUNDS_AVAILABLE_AT_ONCE: &str = "pm_card_bypassPending";
const CHECKOUT_MINUTES: i64 = 31;

const PAUSE: Duration = Duration::from_secs(2);
const SHORT_WAIT: u32 = 30;
const LONG_WAIT: u32 = 150;

const TRANSFERS_STATUS: &str =
    "/configuration/recipient/capabilities/stripe_balance/stripe_transfers/status";
const RECIPIENT_PAYOUTS_STATUS: &str =
    "/configuration/recipient/capabilities/stripe_balance/payouts/status";
const MERCHANT_PAYOUTS_STATUS: &str =
    "/configuration/merchant/capabilities/stripe_balance/payouts/status";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    ExpressHost,
    OnboardingLink,
    ExpressManualPayouts,
    Host,
    BankAccount,
    TransfersActive,
    ManualPayouts,
    CheckoutSession,
    Hold,
    Capture,
    HostBalance,
    Payout,
    CancelledHold,
    FullRefund,
    HalfRefund,
    FailingPayout,
}

impl Step {
    const ALL: [Self; 16] = [
        Self::ExpressHost,
        Self::OnboardingLink,
        Self::ExpressManualPayouts,
        Self::Host,
        Self::BankAccount,
        Self::TransfersActive,
        Self::ManualPayouts,
        Self::CheckoutSession,
        Self::Hold,
        Self::Capture,
        Self::HostBalance,
        Self::Payout,
        Self::CancelledHold,
        Self::FullRefund,
        Self::HalfRefund,
        Self::FailingPayout,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::ExpressHost => "real host shape created (Express, recipient only)",
            Self::OnboardingLink => "hosted onboarding link created",
            Self::ExpressManualPayouts => "manual payouts set on the Express host",
            Self::Host => "scripted host created (no dashboard, recipient only)",
            Self::BankAccount => "test bank account added",
            Self::TransfersActive => "transfers capability active",
            Self::ManualPayouts => "manual payouts set on the scripted host",
            Self::CheckoutSession => "hosted Checkout Session accepted",
            Self::Hold => "card held",
            Self::Capture => "card charged",
            Self::HostBalance => "host balance after the charge",
            Self::Payout => "payout to the host",
            Self::CancelledHold => "second hold cancelled",
            Self::FullRefund => "full refund",
            Self::HalfRefund => "half refund",
            Self::FailingPayout => "payout refused by the bank",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Split {
    total: i64,
    refund: i64,
}

impl Split {
    fn new(total: i64, refund: i64) -> Self {
        Self { total, refund }
    }

    fn kept(self) -> i64 {
        self.total - self.refund
    }

    fn our_fee(self) -> i64 {
        host_booking_fee(self.kept())
    }

    fn host_share(self) -> i64 {
        self.kept() - self.our_fee()
    }

    fn take_back(self) -> i64 {
        self.refund - (host_booking_fee(self.total) - self.our_fee())
    }
}

fn sandbox_key(value: Option<String>) -> Result<String, String> {
    let value = value.unwrap_or_default();
    if value.is_empty() {
        return Err(format!("{KEY_VARIABLE} is empty"));
    }
    let is_sandbox = SANDBOX_PREFIXES
        .iter()
        .any(|prefix| value.len() > prefix.len() && value.starts_with(prefix));
    if !is_sandbox || !value.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(format!(
            "{KEY_VARIABLE} must be a sandbox key that starts with sk_test_ or rk_test_"
        ));
    }
    Ok(value)
}

#[derive(Debug)]
struct Problem {
    reason: String,
    refusal_code: Option<String>,
}

impl Problem {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            refusal_code: None,
        }
    }

    fn is_payout_refusal(&self) -> bool {
        self.refusal_code
            .as_deref()
            .is_some_and(|code| code != "balance_insufficient")
    }
}

impl From<StripeFailure> for Problem {
    fn from(failure: StripeFailure) -> Self {
        match failure {
            StripeFailure::Api(error) => {
                let mut reason = format!("Stripe refused with {}", error.status);
                for (name, value) in [
                    ("type", &error.kind),
                    ("code", &error.code),
                    ("field", &error.param),
                    ("request", &error.request_id),
                    ("message", &error.message),
                ] {
                    if !value.is_empty() {
                        reason.push_str(&format!(", {name} {value}"));
                    }
                }
                Self {
                    reason,
                    refusal_code: Some(error.code),
                }
            }
            StripeFailure::Unreadable(_) => Self::new("Stripe's reply could not be read"),
            StripeFailure::Transport(_) => Self::new("no reply from Stripe"),
        }
    }
}

fn text<'a>(reply: &'a Value, pointer: &str) -> Result<&'a str, Problem> {
    reply
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| Problem::new(format!("the reply had no {pointer}")))
}

fn cents(reply: &Value, pointer: &str) -> Result<i64, Problem> {
    reply
        .pointer(pointer)
        .and_then(Value::as_i64)
        .ok_or_else(|| Problem::new(format!("the reply had no {pointer}")))
}

fn expect_text(reply: &Value, pointer: &str, wanted: &str) -> Result<(), Problem> {
    let got = text(reply, pointer)?;
    if got == wanted {
        return Ok(());
    }
    Err(Problem::new(format!(
        "{pointer} is {got}, expected {wanted}"
    )))
}

fn expect_cents(what: &str, got: i64, wanted: i64) -> Result<(), Problem> {
    if got == wanted {
        return Ok(());
    }
    Err(Problem::new(format!(
        "{what} is {}, expected {}",
        dollars(got),
        dollars(wanted)
    )))
}

fn requirement_names(account: &Value) -> String {
    let names: Vec<&str> = account
        .pointer("/requirements/entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["description"].as_str())
        .collect();
    if names.is_empty() {
        "nothing listed".to_owned()
    } else {
        names.join(", ")
    }
}

struct NewAccount {
    id: String,
    version: &'static str,
    note: String,
}

struct Host {
    id: String,
    version: &'static str,
    bank: String,
    merchant_added: bool,
}

struct Booking {
    payment_intent: String,
    charge: String,
    transfer: String,
    application_fee: String,
    host_payment: String,
}

struct Moved {
    amount: i64,
    fee: i64,
    net: i64,
}

struct Proof {
    client: Client,
    run: String,
    pause: Duration,
    results: Vec<(Step, bool)>,
    lines: Vec<String>,
}

impl Proof {
    fn new(client: Client, pause: Duration) -> Self {
        Self {
            client: client.with_version(STABLE_VERSION),
            run: Uuid::new_v4().to_string(),
            pause,
            results: Vec::new(),
            lines: Vec::new(),
        }
    }

    fn say(&mut self, line: String) {
        println!("{line}");
        self.lines.push(line);
    }

    fn record<T>(&mut self, step: Step, outcome: Result<(T, String), Problem>) -> Option<T> {
        let (passed, detail, value) = match outcome {
            Ok((value, detail)) => (true, detail, Some(value)),
            Err(problem) => (false, problem.reason, None),
        };
        let verdict = if passed { "PASS" } else { "FAIL" };
        self.results.push((step, passed));
        self.say(format!("{verdict}  {}: {detail}", step.label()));
        value
    }

    fn finish(&mut self) -> bool {
        for step in Step::ALL {
            if !self.results.iter().any(|(done, _)| *done == step) {
                self.record::<()>(
                    step,
                    Err(Problem::new("not reached, an earlier step failed")),
                );
            }
        }
        let passed = self.results.iter().filter(|(_, passed)| *passed).count();
        self.say(format!("{passed} of {} steps passed", Step::ALL.len()));
        passed == Step::ALL.len()
    }

    fn key(&self, name: &str) -> String {
        format!("stripe-proof-{}-{name}", self.run)
    }

    fn acting_as(&self, account: &str) -> Client {
        self.client.for_account(account)
    }

    async fn wait_for<T>(
        &self,
        what: &str,
        tries: u32,
        look: impl AsyncFn() -> Result<Option<T>, Problem>,
    ) -> Result<T, Problem> {
        for _ in 0..tries {
            if let Some(found) = look().await? {
                return Ok(found);
            }
            tokio::time::sleep(self.pause).await;
        }
        Err(Problem::new(format!("gave up waiting for {what}")))
    }

    async fn run(&mut self) -> bool {
        self.prove_express_host().await;
        if let Some(mut host) = self.prove_ready_host().await {
            self.prove_payments(&mut host).await;
        }
        self.finish()
    }

    async fn prove_express_host(&mut self) {
        let created = self.create_account("express-host", &express_host()).await;
        let Some(account) = self.record_account(Step::ExpressHost, created) else {
            return;
        };
        let link = self.onboarding_link(&account).await;
        self.record(Step::OnboardingLink, link);
        let manual = self.set_manual_payouts(&account.id, "express-manual").await;
        self.record(
            Step::ExpressManualPayouts,
            manual.map(|()| ((), account.id.clone())),
        );
    }

    async fn prove_ready_host(&mut self) -> Option<Host> {
        let created = self.create_account("scripted-host", &scripted_host()).await;
        let account = self.record_account(Step::Host, created)?;
        let bank = self
            .add_bank_account(&account.id, WORKING_BANK_ACCOUNT, "working-bank")
            .await;
        let bank = self.record(Step::BankAccount, bank)?;
        let active = self.transfers_active(&account).await;
        self.record(Step::TransfersActive, active)?;
        let mut host = Host {
            id: account.id,
            version: account.version,
            bank,
            merchant_added: false,
        };
        let manual = self.manual_payouts_or_merchant(&mut host).await;
        self.record(Step::ManualPayouts, manual);
        Some(host)
    }

    async fn prove_payments(&mut self, host: &mut Host) {
        let session = self.checkout_session(&host.id).await;
        self.record(Step::CheckoutSession, session);

        let first = self.first_booking(host).await;
        if first.is_some() {
            let payout = self.pay_host(host).await;
            self.record(Step::Payout, payout);
        }

        let cancelled = self.cancelled_hold(&host.id).await;
        self.record(Step::CancelledHold, cancelled);

        let full = self.refunded_booking(&host.id, TOTAL, "full").await;
        self.record(Step::FullRefund, full);

        let half = self.refunded_booking(&host.id, HALF, "half").await;
        if self.record(Step::HalfRefund, half).is_some() {
            let failing = self.failing_payout(&host.id).await;
            self.record(Step::FailingPayout, failing);
        }
    }

    fn record_account(
        &mut self,
        step: Step,
        created: Result<NewAccount, Problem>,
    ) -> Option<NewAccount> {
        self.record(
            step,
            created.map(|account| {
                let detail = format!("{} on version {}", account.id, account.note);
                (account, detail)
            }),
        )
    }

    async fn create_account(&self, name: &str, body: &Value) -> Result<NewAccount, Problem> {
        let stable = self
            .create_account_on(STABLE_VERSION, &format!("{name}-stable"), body)
            .await;
        let refused = match stable {
            Ok(id) => {
                return Ok(NewAccount {
                    id,
                    version: STABLE_VERSION,
                    note: STABLE_VERSION.to_owned(),
                });
            }
            Err(problem) if problem.refusal_code.is_some() => problem.reason,
            Err(problem) => return Err(problem),
        };
        match self
            .create_account_on(PREVIEW_VERSION, &format!("{name}-preview"), body)
            .await
        {
            Ok(id) => Ok(NewAccount {
                id,
                version: PREVIEW_VERSION,
                note: format!("{PREVIEW_VERSION}, because on {STABLE_VERSION} {refused}"),
            }),
            Err(problem) => Err(Problem::new(format!(
                "{STABLE_VERSION}: {refused}; {PREVIEW_VERSION}: {}",
                problem.reason
            ))),
        }
    }

    async fn create_account_on(
        &self,
        version: &str,
        name: &str,
        body: &Value,
    ) -> Result<String, Problem> {
        let account: Value = self
            .client
            .with_version(version)
            .post_json(ACCOUNTS, body, Some(&self.key(name)))
            .await?;
        if account["livemode"] != json!(false) {
            return Err(Problem::new("Stripe did not say this is a sandbox"));
        }
        Ok(text(&account, "/id")?.to_owned())
    }

    async fn onboarding_link(&self, account: &NewAccount) -> Result<((), String), Problem> {
        let body = json!({
            "account": account.id,
            "use_case": {
                "type": "account_onboarding",
                "account_onboarding": {
                    "collection_options": { "fields": "eventually_due" },
                    "return_url": "https://example.com/return",
                    "refresh_url": "https://example.com/refresh"
                }
            }
        });
        let link: Value = self
            .client
            .with_version(account.version)
            .post_json(
                "/v2/core/account_links",
                &body,
                Some(&self.key("onboarding-link")),
            )
            .await?;
        if !text(&link, "/url")?.starts_with("https://") {
            return Err(Problem::new("the reply had no web address"));
        }
        Ok(((), format!("{}, link hidden", account.id)))
    }

    async fn set_manual_payouts(&self, account: &str, name: &str) -> Result<(), Problem> {
        let settings: Value = self
            .acting_as(account)
            .post(
                "/v1/balance_settings",
                &form(&[("payments[payouts][schedule][interval]", "manual")]),
                Some(&self.key(name)),
            )
            .await?;
        expect_text(&settings, "/payments/payouts/schedule/interval", "manual")
    }

    async fn add_bank_account(
        &self,
        account: &str,
        number: &str,
        name: &str,
    ) -> Result<(String, String), Problem> {
        let bank = bank_account(number);
        let path = format!("/v1/accounts/{account}/external_accounts");
        let stable: Result<Value, StripeFailure> = self
            .client
            .post(&path, &bank, Some(&self.key(&format!("{name}-stable"))))
            .await;
        let (added, version) = match stable {
            Ok(added) => (added, STABLE_VERSION),
            Err(StripeFailure::Api(_)) => {
                let added: Value = self
                    .acting_as(account)
                    .with_version(PREVIEW_VERSION)
                    .post(
                        "/v1/external_accounts",
                        &bank,
                        Some(&self.key(&format!("{name}-preview"))),
                    )
                    .await?;
                (added, PREVIEW_VERSION)
            }
            Err(failure) => return Err(failure.into()),
        };
        let id = text(&added, "/id")?.to_owned();
        let detail = format!("{id} on version {version}");
        Ok((id, detail))
    }

    async fn account(&self, id: &str, version: &str, include: &[&str]) -> Result<Value, Problem> {
        let mut query = Form::default();
        for (index, field) in include.iter().enumerate() {
            query.add(&format!("include[{index}]"), *field);
        }
        Ok(self
            .client
            .with_version(version)
            .get(&format!("{ACCOUNTS}/{id}"), &query)
            .await?)
    }

    async fn transfers_active(&self, account: &NewAccount) -> Result<((), String), Problem> {
        let include = ["configuration.recipient", "requirements"];
        let active = self
            .wait_for("the transfers capability", SHORT_WAIT, async || {
                let latest = self.account(&account.id, account.version, &include).await?;
                Ok((text(&latest, TRANSFERS_STATUS)? == "active").then_some(latest))
            })
            .await;
        match active {
            Ok(latest) => {
                let payouts = text(&latest, RECIPIENT_PAYOUTS_STATUS).unwrap_or("not shown");
                Ok(((), format!("{}, payouts capability {payouts}", account.id)))
            }
            Err(problem) => {
                let latest = self.account(&account.id, account.version, &include).await?;
                Err(Problem::new(format!(
                    "{}; status {}; Stripe still wants: {}",
                    problem.reason,
                    text(&latest, TRANSFERS_STATUS)?,
                    requirement_names(&latest)
                )))
            }
        }
    }

    async fn add_merchant(&self, host: &mut Host) -> Result<(), Problem> {
        let body = json!({
            "configuration": {
                "merchant": {
                    "mcc": "7011",
                    "capabilities": { "card_payments": { "requested": true } }
                }
            },
            "include": ["configuration.merchant"]
        });
        let _: Value = self
            .client
            .with_version(host.version)
            .post_json(
                &format!("{ACCOUNTS}/{}", host.id),
                &body,
                Some(&self.key("add-merchant")),
            )
            .await?;
        host.merchant_added = true;
        self.wait_for("the merchant payouts capability", SHORT_WAIT, async || {
            let latest = self
                .account(&host.id, host.version, &["configuration.merchant"])
                .await?;
            Ok((text(&latest, MERCHANT_PAYOUTS_STATUS)? == "active").then_some(()))
        })
        .await
    }

    async fn manual_payouts_or_merchant(&self, host: &mut Host) -> Result<((), String), Problem> {
        let refused = match self.set_manual_payouts(&host.id, "manual").await {
            Ok(()) => return Ok(((), format!("{}, recipient only", host.id))),
            Err(problem) if problem.is_payout_refusal() => problem.reason,
            Err(problem) => return Err(problem),
        };
        self.add_merchant(host).await.map_err(|problem| {
            Problem::new(format!(
                "recipient only: {refused}; adding merchant: {}",
                problem.reason
            ))
        })?;
        self.set_manual_payouts(&host.id, "manual-merchant").await?;
        Ok((
            (),
            format!(
                "{}, needed the merchant configuration, because recipient only: {refused}",
                host.id
            ),
        ))
    }

    async fn checkout_session(&self, host: &str) -> Result<((), String), Problem> {
        let expires_at = chrono::Utc::now().timestamp() + CHECKOUT_MINUTES * 60;
        let session: Value = self
            .client
            .post(
                "/v1/checkout/sessions",
                &form(&[
                    ("mode", "payment"),
                    ("allowed_payment_method_types[0]", "card"),
                    ("line_items[0][quantity]", "1"),
                    ("line_items[0][price_data][currency]", CURRENCY),
                    ("line_items[0][price_data][unit_amount]", &TOTAL.to_string()),
                    (
                        "line_items[0][price_data][product_data][name]",
                        "Sandbox proof stay",
                    ),
                    ("payment_intent_data[capture_method]", "manual"),
                    (
                        "payment_intent_data[application_fee_amount]",
                        &host_booking_fee(TOTAL).to_string(),
                    ),
                    ("payment_intent_data[transfer_data][destination]", host),
                    ("expires_at", &expires_at.to_string()),
                    ("success_url", "https://example.com/success"),
                    ("cancel_url", "https://example.com/cancel"),
                ]),
                Some(&self.key("checkout")),
            )
            .await?;
        let id = text(&session, "/id")?;
        expect_text(&session, "/status", "open")?;
        text(&session, "/url")?;
        let total = cents(&session, "/amount_total")?;
        expect_cents("the Checkout total", total, TOTAL)?;
        let closed: Value = self
            .client
            .post(
                &format!("/v1/checkout/sessions/{id}/expire"),
                &Form::default(),
                Some(&self.key("checkout-expire")),
            )
            .await?;
        expect_text(&closed, "/status", "expired")?;
        Ok(((), format!("{id} for {}, then closed", dollars(total))))
    }

    async fn hold(&self, host: &str, name: &str) -> Result<String, Problem> {
        let held: Value = self
            .client
            .post(
                "/v1/payment_intents",
                &form(&[
                    ("amount", &TOTAL.to_string()),
                    ("currency", CURRENCY),
                    ("allowed_payment_method_types[0]", "card"),
                    ("payment_method", FUNDS_AVAILABLE_AT_ONCE),
                    ("confirm", "true"),
                    ("capture_method", "manual"),
                    (
                        "application_fee_amount",
                        &host_booking_fee(TOTAL).to_string(),
                    ),
                    ("transfer_data[destination]", host),
                ]),
                Some(&self.key(&format!("{name}-hold"))),
            )
            .await?;
        expect_text(&held, "/status", "requires_capture")?;
        expect_cents("the hold", cents(&held, "/amount_capturable")?, TOTAL)?;
        Ok(text(&held, "/id")?.to_owned())
    }

    async fn capture(&self, payment_intent: String, name: &str) -> Result<Booking, Problem> {
        let paid: Value = self
            .client
            .post(
                &format!("/v1/payment_intents/{payment_intent}/capture"),
                &Form::default(),
                Some(&self.key(&format!("{name}-capture"))),
            )
            .await?;
        expect_text(&paid, "/status", "succeeded")?;
        expect_cents("the charge", cents(&paid, "/amount_received")?, TOTAL)?;
        let charge = text(&paid, "/latest_charge")?.to_owned();
        let (transfer, application_fee) = self
            .wait_for("the transfer and our fee", SHORT_WAIT, async || {
                let latest: Value = self
                    .client
                    .get(&format!("/v1/charges/{charge}"), &Form::default())
                    .await?;
                Ok(latest["transfer"]
                    .as_str()
                    .zip(latest["application_fee"].as_str())
                    .map(|(transfer, fee)| (transfer.to_owned(), fee.to_owned())))
            })
            .await?;
        let moved: Value = self
            .client
            .get(&format!("/v1/transfers/{transfer}"), &Form::default())
            .await?;
        expect_cents("the transfer", cents(&moved, "/amount")?, TOTAL)?;
        Ok(Booking {
            host_payment: text(&moved, "/destination_payment")?.to_owned(),
            payment_intent,
            charge,
            transfer,
            application_fee,
        })
    }

    async fn moved(&self, client: &Client, sources: &[&str]) -> Result<Moved, Problem> {
        let mut total = Moved {
            amount: 0,
            fee: 0,
            net: 0,
        };
        for source in sources {
            let query = form(&[("source", source), ("limit", "100")]);
            let rows = self
                .wait_for("a balance transaction", SHORT_WAIT, async || {
                    let page: Value = client.get("/v1/balance_transactions", &query).await?;
                    Ok(page["data"]
                        .as_array()
                        .filter(|rows| !rows.is_empty())
                        .cloned())
                })
                .await?;
            for row in &rows {
                expect_text(row, "/currency", CURRENCY)?;
                total.amount += cents(row, "/amount")?;
                total.fee += cents(row, "/fee")?;
                total.net += cents(row, "/net")?;
            }
        }
        Ok(total)
    }

    async fn available(&self, host: &str) -> Result<i64, Problem> {
        let balance: Value = self
            .acting_as(host)
            .get("/v1/balance", &Form::default())
            .await?;
        let rows = balance["available"]
            .as_array()
            .ok_or_else(|| Problem::new("the reply had no /available"))?;
        rows.iter()
            .filter(|row| row["currency"] == CURRENCY)
            .map(|row| cents(row, "/amount"))
            .sum()
    }

    async fn wait_for_available(&self, host: &str, wanted: i64) -> Result<(), Problem> {
        let settled = self
            .wait_for("the host balance", SHORT_WAIT, async || {
                Ok((self.available(host).await? == wanted).then_some(()))
            })
            .await;
        match settled {
            Ok(()) => Ok(()),
            Err(_) => expect_cents("the host balance", self.available(host).await?, wanted),
        }
    }

    async fn first_booking(&mut self, host: &Host) -> Option<()> {
        let held = self.hold(&host.id, "first").await;
        let payment_intent = self.record(
            Step::Hold,
            held.map(|id| {
                let detail = format!("{id} for {}", dollars(TOTAL));
                (id, detail)
            }),
        )?;
        let captured = self.capture(payment_intent, "first").await;
        let booking = self.record(
            Step::Capture,
            captured.map(|booking| {
                let detail = format!(
                    "{} {} {} {} for {}",
                    booking.payment_intent,
                    booking.charge,
                    booking.transfer,
                    booking.application_fee,
                    dollars(TOTAL)
                );
                (booking, detail)
            }),
        )?;
        let balance = self.check_first_balance(&host.id, &booking).await;
        self.record(Step::HostBalance, balance)
    }

    async fn check_first_balance(
        &self,
        host: &str,
        booking: &Booking,
    ) -> Result<((), String), Problem> {
        let split = Split::new(TOTAL, 0);
        let platform = self.check_split(host, split, booking, None).await?;
        self.wait_for_available(host, split.host_share()).await?;
        Ok(((), format!("{}, {platform}", dollars(split.host_share()))))
    }

    async fn check_split(
        &self,
        host: &str,
        split: Split,
        booking: &Booking,
        refund: Option<(&str, &str, &str)>,
    ) -> Result<String, Problem> {
        let mut ours = vec![
            booking.charge.as_str(),
            booking.transfer.as_str(),
            booking.application_fee.as_str(),
        ];
        let mut theirs = vec![booking.host_payment.as_str()];
        if let Some((refund, reversal, host_refund)) = refund {
            ours.extend([refund, reversal]);
            theirs.push(host_refund);
        }
        let host_moved = self.moved(&self.acting_as(host), &theirs).await?;
        expect_cents("the host's share", host_moved.net, split.host_share())?;
        let platform = self.moved(&self.client, &ours).await?;
        expect_cents("our fee", platform.amount, split.our_fee())?;
        Ok(format!(
            "our fee {}, Stripe's cost {}, we end with {}",
            dollars(platform.amount),
            dollars(platform.fee),
            dollars(platform.net)
        ))
    }

    async fn create_payout(
        &self,
        host: &str,
        bank: &str,
        amount: i64,
        name: &str,
    ) -> Result<Value, Problem> {
        let payout: Value = self
            .acting_as(host)
            .post(
                "/v1/payouts",
                &form(&[
                    ("amount", &amount.to_string()),
                    ("currency", CURRENCY),
                    ("destination", bank),
                ]),
                Some(&self.key(name)),
            )
            .await?;
        expect_cents("the payout", cents(&payout, "/amount")?, amount)?;
        Ok(payout)
    }

    async fn pay_host(&self, host: &mut Host) -> Result<((), String), Problem> {
        let amount = Split::new(TOTAL, 0).host_share();
        let first = self
            .create_payout(&host.id, &host.bank, amount, "payout")
            .await;
        let (payout, note) = match first {
            Err(problem) if problem.is_payout_refusal() && !host.merchant_added => {
                self.add_merchant(host).await.map_err(|merchant| {
                    Problem::new(format!(
                        "recipient only: {}; adding merchant: {}",
                        problem.reason, merchant.reason
                    ))
                })?;
                let payout = self
                    .create_payout(&host.id, &host.bank, amount, "payout-merchant")
                    .await?;
                let note = format!(
                    "needed the merchant configuration, because recipient only: {}",
                    problem.reason
                );
                (payout, note)
            }
            other => {
                let shape = if host.merchant_added {
                    "with the merchant configuration"
                } else {
                    "recipient only"
                };
                (other?, shape.to_owned())
            }
        };
        let status = text(&payout, "/status")?;
        if !matches!(status, "pending" | "in_transit" | "paid") {
            return Err(Problem::new(format!("the payout is {status}")));
        }
        self.wait_for_available(&host.id, 0).await?;
        Ok((
            (),
            format!(
                "{} for {}, {status}, {note}",
                text(&payout, "/id")?,
                dollars(amount)
            ),
        ))
    }

    async fn cancelled_hold(&self, host: &str) -> Result<((), String), Problem> {
        let before = self.available(host).await?;
        let payment_intent = self.hold(host, "second").await?;
        let cancelled: Value = self
            .client
            .post(
                &format!("/v1/payment_intents/{payment_intent}/cancel"),
                &Form::default(),
                Some(&self.key("second-cancel")),
            )
            .await?;
        expect_text(&cancelled, "/status", "canceled")?;
        let charged = cents(&cancelled, "/amount_received")?;
        expect_cents("the amount charged", charged, 0)?;
        expect_cents("the host balance", self.available(host).await?, before)?;
        Ok((
            (),
            format!("{payment_intent}, charged {}", dollars(charged)),
        ))
    }

    async fn refunded_booking(
        &self,
        host: &str,
        amount: i64,
        name: &str,
    ) -> Result<((), String), Problem> {
        let split = Split::new(TOTAL, amount);
        let before = self.available(host).await?;
        let payment_intent = self.hold(host, name).await?;
        let booking = self.capture(payment_intent, name).await?;
        self.wait_for_available(host, before + Split::new(TOTAL, 0).host_share())
            .await?;
        let refund: Value = self
            .client
            .post(
                "/v1/refunds",
                &form(&[
                    ("payment_intent", &booking.payment_intent),
                    ("amount", &split.refund.to_string()),
                    ("reverse_transfer", "false"),
                    ("refund_application_fee", "false"),
                ]),
                Some(&self.key(&format!("{name}-refund"))),
            )
            .await?;
        let refund_id = text(&refund, "/id")?;
        let first_status = text(&refund, "/status")?;
        let reversal: Value = self
            .client
            .post(
                &format!("/v1/transfers/{}/reversals", booking.transfer),
                &form(&[
                    ("amount", &split.take_back().to_string()),
                    ("refund_application_fee", "false"),
                ]),
                Some(&self.key(&format!("{name}-take-back"))),
            )
            .await?;
        let reversal_id = text(&reversal, "/id")?;
        self.refund_succeeded(refund_id).await?;
        let platform = self
            .check_split(
                host,
                split,
                &booking,
                Some((
                    refund_id,
                    reversal_id,
                    text(&reversal, "/destination_payment_refund")?,
                )),
            )
            .await?;
        self.wait_for_available(host, before + split.host_share())
            .await?;
        Ok((
            (),
            format!(
                "{} {refund_id} {reversal_id}, guest got {}, taken back {}, host keeps {}, {platform}, refund was {first_status} before the take-back",
                booking.charge,
                dollars(split.refund),
                dollars(split.take_back()),
                dollars(split.host_share())
            ),
        ))
    }

    async fn refund_succeeded(&self, refund: &str) -> Result<(), Problem> {
        self.wait_for("the refund", SHORT_WAIT, async || {
            let latest: Value = self
                .client
                .get(&format!("/v1/refunds/{refund}"), &Form::default())
                .await?;
            match text(&latest, "/status")? {
                "succeeded" => Ok(Some(())),
                "pending" => Ok(None),
                status => Err(Problem::new(format!("the refund is {status}"))),
            }
        })
        .await
    }

    async fn failing_payout(&self, host: &str) -> Result<((), String), Problem> {
        let amount = Split::new(TOTAL, HALF).host_share();
        let before = self.available(host).await?;
        let (bank, _) = self
            .add_bank_account(host, FAILING_BANK_ACCOUNT, "failing-bank")
            .await?;
        let payout = self
            .create_payout(host, &bank, amount, "failing-payout")
            .await?;
        let id = text(&payout, "/id")?;
        let failed = self
            .wait_for("the bank to refuse", LONG_WAIT, async || {
                let latest: Value = self
                    .acting_as(host)
                    .get(&format!("/v1/payouts/{id}"), &Form::default())
                    .await?;
                Ok((text(&latest, "/status")? == "failed").then_some(latest))
            })
            .await?;
        expect_text(&failed, "/failure_code", FAILING_BANK_CODE)?;
        self.wait_for_available(host, before).await?;
        Ok((
            (),
            format!(
                "{id} for {}, {FAILING_BANK_CODE}, money back in the host balance",
                dollars(amount)
            ),
        ))
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let key = match sandbox_key(std::env::var(KEY_VARIABLE).ok()) {
        Ok(key) => key,
        Err(reason) => {
            eprintln!("{reason}");
            return ExitCode::from(2);
        }
    };
    if Proof::new(Client::new(key), PAUSE).run().await {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
#[path = "stripe_proof/tests.rs"]
mod tests;
