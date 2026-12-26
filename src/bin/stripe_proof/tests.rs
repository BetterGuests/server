use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};

use super::*;

const LINK: &str = "https://accounts.stripe.com/r/acct_1#neverShowThis";
const CLIENT_SECRET: &str = "pi_1_secret_neverShowThis";
const STRIPE_CARD_FEE: i64 = 2_930;

#[derive(Clone, Copy, Default)]
struct Behaviour {
    refuse_stable_accounts: bool,
    refuse_recipient_manual: bool,
    refuse_recipient_payout: bool,
    take_back_off_by: i64,
    transfers_stay_restricted: bool,
}

#[derive(Default)]
struct Ledger {
    behaviour: Behaviour,
    ids: usize,
    merchant_added: bool,
    host_available: i64,
    rows: HashMap<String, Vec<Value>>,
    objects: HashMap<String, Value>,
    calls: Vec<Call>,
}

#[derive(Clone)]
struct Call {
    method: Method,
    path: String,
    version: String,
    account: String,
    content_type: String,
    key: String,
    fields: HashMap<String, String>,
    body: String,
}

type Shared = Arc<Mutex<Ledger>>;
type Reply = (StatusCode, String);

fn ok(value: Value) -> Reply {
    (StatusCode::OK, value.to_string())
}

fn refused(code: &str) -> Reply {
    (
        StatusCode::BAD_REQUEST,
        json!({ "error": { "type": "invalid_request_error", "code": code, "message": CLIENT_SECRET } })
            .to_string(),
    )
}

impl Ledger {
    fn id(&mut self, prefix: &str) -> String {
        self.ids += 1;
        format!("{prefix}_{}", self.ids)
    }

    fn row(&mut self, source: &str, amount: i64, fee: i64) {
        self.rows.entry(source.to_owned()).or_default().push(json!({
            "amount": amount, "fee": fee, "net": amount - fee, "currency": "usd"
        }));
    }

    fn save(&mut self, id: &str, value: Value) -> Reply {
        self.objects.insert(id.to_owned(), value.clone());
        ok(value)
    }

    fn capabilities(&self) -> Value {
        let transfers = if self.behaviour.transfers_stay_restricted {
            "restricted"
        } else {
            "active"
        };
        json!({
            "recipient": { "capabilities": { "stripe_balance": {
                "stripe_transfers": { "status": transfers },
                "payouts": { "status": "active" }
            }}},
            "merchant": { "capabilities": { "stripe_balance": {
                "payouts": { "status": "active" }
            }}}
        })
    }

    fn capture(&mut self, payment_intent: &str) -> Reply {
        let (charge, transfer, fee, payment) =
            (self.id("ch"), self.id("tr"), self.id("fee"), self.id("py"));
        let application_fee = host_booking_fee(TOTAL);
        self.row(&charge, TOTAL, STRIPE_CARD_FEE);
        self.row(&transfer, -TOTAL, 0);
        self.row(&fee, application_fee, 0);
        self.row(&payment, TOTAL, application_fee);
        self.host_available += TOTAL - application_fee;
        self.save(
            &charge,
            json!({ "id": charge, "transfer": transfer, "application_fee": fee }),
        );
        self.save(
            &transfer,
            json!({ "id": transfer, "amount": TOTAL, "destination_payment": payment }),
        );
        ok(json!({
            "id": payment_intent, "status": "succeeded", "amount_received": TOTAL,
            "latest_charge": charge, "client_secret": CLIENT_SECRET
        }))
    }

    fn pay_out(&mut self, call: &Call) -> Reply {
        if self.behaviour.refuse_recipient_payout && !self.merchant_added {
            return refused("payouts_not_allowed");
        }
        let amount: i64 = call.fields["amount"].parse().unwrap();
        if amount > self.host_available {
            return refused("balance_insufficient");
        }
        let id = self.id("po");
        let fails = self.objects[&call.fields["destination"]]["number"] == FAILING_BANK_ACCOUNT;
        let later = if fails {
            json!({ "id": id, "amount": amount, "status": "failed", "failure_code": "no_account" })
        } else {
            self.host_available -= amount;
            json!({ "id": id, "amount": amount, "status": "pending" })
        };
        self.objects.insert(id.clone(), later);
        ok(json!({ "id": id, "amount": amount, "status": "pending" }))
    }

    fn answer(&mut self, call: &Call) -> Reply {
        let parts: Vec<&str> = call.path.trim_start_matches('/').split('/').collect();
        let amount = call
            .fields
            .get("amount")
            .and_then(|value| value.parse::<i64>().ok());
        match (call.method.as_str(), parts.as_slice()) {
            ("POST", ["v2", "core", "accounts"]) => {
                if self.behaviour.refuse_stable_accounts && call.version == STABLE_VERSION {
                    return refused("accounts_v2_access_blocked");
                }
                let id = self.id("acct");
                ok(json!({ "id": id, "livemode": false }))
            }
            ("POST", ["v2", "core", "account_links"]) => ok(json!({ "url": LINK })),
            ("POST", ["v2", "core", "accounts", id]) => {
                self.merchant_added = true;
                ok(json!({ "id": id }))
            }
            ("GET", ["v2", "core", "accounts", id]) => ok(json!({
                "id": id,
                "configuration": self.capabilities(),
                "requirements": { "entries": [{ "description": "identity.individual.phone" }] }
            })),
            ("POST", ["v1", "balance_settings"]) => {
                if self.behaviour.refuse_recipient_manual && !self.merchant_added {
                    return refused("manual_not_allowed");
                }
                ok(json!({ "payments": { "payouts": { "schedule": { "interval": "manual" }}}}))
            }
            ("POST", ["v1", "accounts", _, "external_accounts"]) => {
                let id = self.id("ba");
                let number = &call.fields["external_account[account_number]"];
                self.save(&id, json!({ "id": id, "number": number }))
            }
            ("POST", ["v1", "checkout", "sessions"]) => ok(json!({
                "id": "cs_test_1", "status": "open", "amount_total": TOTAL,
                "url": "https://checkout.stripe.com/c/pay/neverShowThis"
            })),
            ("POST", ["v1", "checkout", "sessions", id, "expire"]) => {
                ok(json!({ "id": id, "status": "expired" }))
            }
            ("POST", ["v1", "payment_intents"]) => {
                let id = self.id("pi");
                ok(json!({
                    "id": id, "status": "requires_capture", "amount_capturable": amount,
                    "client_secret": CLIENT_SECRET
                }))
            }
            ("POST", ["v1", "payment_intents", id, "capture"]) => self.capture(id),
            ("POST", ["v1", "payment_intents", id, "cancel"]) => {
                ok(json!({ "id": id, "status": "canceled", "amount_received": 0 }))
            }
            ("POST", ["v1", "refunds"]) => {
                let id = self.id("re");
                self.row(&id, -amount.unwrap(), 0);
                self.objects
                    .insert(id.clone(), json!({ "id": id, "status": "succeeded" }));
                ok(json!({ "id": id, "status": "pending" }))
            }
            ("POST", ["v1", "transfers", _, "reversals"]) => {
                let taken = amount.unwrap() + self.behaviour.take_back_off_by;
                if taken > self.host_available {
                    return refused("insufficient_funds");
                }
                let (id, host_refund) = (self.id("trr"), self.id("pyr"));
                self.row(&id, taken, 0);
                self.row(&host_refund, -taken, 0);
                self.host_available -= taken;
                ok(json!({ "id": id, "destination_payment_refund": host_refund }))
            }
            ("POST", ["v1", "payouts"]) => self.pay_out(call),
            ("GET", ["v1", "balance"]) => ok(json!({
                "available": [{ "amount": self.host_available, "currency": "usd" }]
            })),
            ("GET", ["v1", "balance_transactions"]) => {
                ok(json!({ "data": self.rows.get(&call.fields["source"]) }))
            }
            ("GET", ["v1", "charges" | "transfers" | "refunds" | "payouts", id]) => {
                ok(self.objects[*id].clone())
            }
            _ => refused("unknown_path"),
        }
    }
}

async fn serve(
    State(ledger): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> Reply {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    let encoded = format!("{}&{body}", uri.query().unwrap_or_default());
    let call = Call {
        method,
        path: uri.path().to_owned(),
        version: header("stripe-version"),
        account: header("stripe-account"),
        content_type: header("content-type"),
        key: header("idempotency-key"),
        fields: url::form_urlencoded::parse(encoded.as_bytes())
            .into_owned()
            .collect(),
        body,
    };
    let mut ledger = ledger.lock().unwrap();
    ledger.calls.push(call.clone());
    ledger.answer(&call)
}

struct Outcome {
    passed: bool,
    lines: Vec<String>,
    calls: Vec<Call>,
}

impl Outcome {
    fn line(&self, step: Step) -> &str {
        self.lines
            .iter()
            .find(|line| line.contains(step.label()))
            .unwrap()
    }

    fn failed_steps(&self) -> Vec<Step> {
        Step::ALL
            .into_iter()
            .filter(|step| self.line(*step).starts_with("FAIL"))
            .collect()
    }

    fn calls_to(&self, path: &str) -> Vec<&Call> {
        self.calls.iter().filter(|call| call.path == path).collect()
    }
}

async fn rehearse(behaviour: Behaviour) -> Outcome {
    let ledger = Shared::new(Mutex::new(Ledger {
        behaviour,
        ..Ledger::default()
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = Client::new("sk_test_neverShowThis".to_owned());
    client.set_base_url(&format!("http://{}", listener.local_addr().unwrap()));
    let router = Router::new().fallback(serve).with_state(ledger.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let mut proof = Proof::new(client, Duration::ZERO);
    let passed = proof.run().await;
    server.abort();
    let calls = ledger.lock().unwrap().calls.clone();
    Outcome {
        passed,
        lines: proof.lines,
        calls,
    }
}

#[test]
fn amounts_match_the_money_rules() {
    for (name, refund, fee, host_share, take_back) in [
        ("no refund", 0, 10_030, 89_970, 0),
        ("half refund", 50_000, 5_030, 44_970, 45_000),
        ("full refund", 100_000, 0, 0, 89_970),
    ] {
        let split = Split::new(TOTAL, refund);
        assert_eq!(split.our_fee(), fee, "{name}");
        assert_eq!(split.host_share(), host_share, "{name}");
        assert_eq!(split.take_back(), take_back, "{name}");
    }
}

#[test]
fn every_cent_is_accounted_for_and_only_a_tiny_remainder_overdraws_the_host() {
    for total in [100, 101, 9_999, 10_005, 100_000] {
        let before = Split::new(total, 0);
        for refund in 0..=total {
            let split = Split::new(total, refund);
            assert_eq!(split.refund + split.our_fee() + split.host_share(), total);
            assert_eq!(before.host_share() - split.take_back(), split.host_share());
            assert_eq!(
                split.take_back() > before.host_share(),
                (1..=32).contains(&split.kept()),
                "{total} refund {refund}"
            );
        }
    }
}

#[test]
fn money_is_shown_in_dollars() {
    for (cents, shown) in [
        (0, "$0.00"),
        (5, "$0.05"),
        (89_970, "$899.70"),
        (100_000, "$1,000.00"),
        (123_456_789, "$1,234,567.89"),
        (-2_930, "-$29.30"),
    ] {
        assert_eq!(dollars(cents), shown);
    }
}

#[test]
fn only_a_sandbox_key_is_accepted_and_no_key_is_echoed() {
    for key in ["sk_test_abc", "rk_test_abc"] {
        assert_eq!(sandbox_key(Some(key.to_owned())).unwrap(), key);
    }
    assert!(sandbox_key(None).is_err());
    for key in [
        "",
        "sk_test_",
        "sk_live_abc",
        "rk_live_abc",
        "pk_test_abc",
        " sk_test_abc",
        "sk_test_abc\n",
        "xsk_test_abc",
    ] {
        let refusal = sandbox_key(Some(key.to_owned())).unwrap_err();
        assert!(!refusal.contains("abc"), "{refusal}");
    }
}

#[tokio::test]
async fn a_rehearsal_passes_every_step_without_showing_a_secret() {
    let outcome = rehearse(Behaviour::default()).await;
    assert!(outcome.passed, "{:#?}", outcome.lines);
    assert_eq!(outcome.lines.len(), Step::ALL.len() + 1);
    for line in &outcome.lines {
        assert!(!line.contains("neverShowThis"), "{line}");
        assert!(!line.contains("http"), "{line}");
    }
    assert!(outcome.line(Step::Host).contains(STABLE_VERSION));
    assert!(outcome.line(Step::Payout).contains("recipient only"));
    assert!(outcome.line(Step::HostBalance).contains("$899.70"));
    let half = outcome.line(Step::HalfRefund);
    for amount in ["$500.00", "$450.00", "$449.70", "$50.30"] {
        assert!(half.contains(amount), "{amount} missing: {half}");
    }
}

#[tokio::test]
async fn the_calls_carry_the_money_rules() {
    let outcome = rehearse(Behaviour::default()).await;
    let mut keys: Vec<&str> = Vec::new();
    for call in &outcome.calls {
        let is_v2 = call.path.starts_with("/v2/");
        assert_eq!(call.content_type == "application/json", is_v2);
        if call.method == Method::POST {
            assert!(!call.key.is_empty(), "{} had no key", call.path);
            keys.push(&call.key);
        }
    }
    let sent = keys.len();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), sent, "an idempotency key was used twice");
    for call in outcome.calls_to("/v1/payment_intents") {
        assert_eq!(call.fields["amount"], "100000");
        assert_eq!(call.fields["application_fee_amount"], "10030");
        assert_eq!(call.fields["capture_method"], "manual");
        assert!(call.fields["transfer_data[destination]"].starts_with("acct_"));
        assert!(call.account.is_empty());
    }
    for call in outcome.calls_to("/v1/payouts") {
        assert!(call.account.starts_with("acct_"));
    }
    for call in outcome.calls_to("/v1/refunds") {
        assert_eq!(call.fields["reverse_transfer"], "false");
        assert_eq!(call.fields["refund_application_fee"], "false");
    }
    let accounts = outcome.calls_to(ACCOUNTS);
    assert_eq!(accounts.len(), 2);
    for (call, dashboard) in accounts.iter().zip(["express", "none"]) {
        let body: Value = serde_json::from_str(&call.body).unwrap();
        assert_eq!(body["dashboard"], dashboard);
        assert!(body["configuration"]["merchant"].is_null());
    }
}

#[tokio::test]
async fn the_preview_version_is_used_and_named_when_the_stable_one_is_refused() {
    let outcome = rehearse(Behaviour {
        refuse_stable_accounts: true,
        ..Behaviour::default()
    })
    .await;
    assert!(outcome.passed, "{:#?}", outcome.lines);
    let line = outcome.line(Step::ExpressHost);
    assert!(line.contains(PREVIEW_VERSION), "{line}");
    assert!(line.contains("accounts_v2_access_blocked"), "{line}");
    for call in outcome.calls_to("/v2/core/account_links") {
        assert_eq!(call.version, PREVIEW_VERSION);
    }
}

#[tokio::test]
async fn merchant_is_added_once_when_recipient_only_is_refused() {
    let refused_schedule = Behaviour {
        refuse_recipient_manual: true,
        ..Behaviour::default()
    };
    let refused_payout = Behaviour {
        refuse_recipient_payout: true,
        ..Behaviour::default()
    };
    for (behaviour, step, failed) in [
        (
            refused_schedule,
            Step::ManualPayouts,
            vec![Step::ExpressManualPayouts],
        ),
        (refused_payout, Step::Payout, vec![]),
    ] {
        let outcome = rehearse(behaviour).await;
        assert_eq!(outcome.failed_steps(), failed, "{:#?}", outcome.lines);
        let line = outcome.line(step);
        assert!(line.contains("needed the merchant"), "{line}");
        let added = outcome
            .calls
            .iter()
            .filter(|call| call.body.contains("card_payments"))
            .count();
        assert_eq!(added, 1);
    }
}

#[tokio::test]
async fn one_wrong_cent_fails_the_refunds() {
    let outcome = rehearse(Behaviour {
        take_back_off_by: -1,
        ..Behaviour::default()
    })
    .await;
    assert!(!outcome.passed);
    assert_eq!(
        outcome.failed_steps(),
        [Step::FullRefund, Step::HalfRefund, Step::FailingPayout]
    );
    assert!(
        outcome
            .line(Step::HalfRefund)
            .contains("$449.71, expected $449.70")
    );
}

#[tokio::test]
async fn steps_that_were_never_reached_count_as_failed() {
    let outcome = rehearse(Behaviour {
        transfers_stay_restricted: true,
        ..Behaviour::default()
    })
    .await;
    assert!(!outcome.passed);
    let line = outcome.line(Step::TransfersActive);
    assert!(line.contains("identity.individual.phone"), "{line}");
    assert!(outcome.line(Step::Payout).contains("not reached"));
    assert!(outcome.calls_to("/v1/payment_intents").is_empty());
}
