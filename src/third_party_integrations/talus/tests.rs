use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::super::signed_hooks::{self, Rejection};
use super::service::{Delivery, settings_from_lookup};
use super::*;

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    authorization: String,
    body: serde_json::Value,
}

struct FakeTalus {
    address: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl FakeTalus {
    async fn start(answer: fn(&Seen) -> (u16, String)) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let app = Router::new().fallback(move |request: Request| {
            let log = log.clone();
            async move {
                let (parts, body) = request.into_parts();
                let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
                let entry = Seen {
                    method: parts.method.to_string(),
                    path: parts.uri.path().to_owned(),
                    authorization: parts
                        .headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_owned(),
                    body: serde_json::from_slice(&bytes).unwrap_or_default(),
                };
                let (status, reply) = answer(&entry);
                log.lock().unwrap().push(entry);
                (
                    StatusCode::from_u16(status).unwrap(),
                    [("content-type", "application/json")],
                    reply,
                )
                    .into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { address, seen }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn client(&self) -> TalusClient {
        TalusClient::new(
            &self.address,
            ApiCredentials {
                account_id: "account_test".to_owned(),
                secret_key: "sk_test".to_owned(),
            },
        )
    }
}

const MERCHANT: &str = r#"{"id":"merchant_01k","phone":null,"email":"host@example.test","lead_onboarding_status":"IN_PROGRESS","payment_onboarding_status":"NOT_STARTED","deactivated":false,"automatic_payouts":true,"created_at":"2026-12-21T00:00:00Z","application_id":null,"lead_id":null,"defaults":{},"devices":[],"receipt_settings":{}}"#;

fn sandbox(seen: &Seen) -> (u16, String) {
    match (seen.method.as_str(), seen.path.as_str()) {
        ("POST", "/v1/merchants") if seen.body["email"] == "taken@example.test" => (
            409,
            r#"{"status_code":409,"error":"MERCHANT_EXISTS"}"#.to_owned(),
        ),
        ("POST", "/v1/merchants") => (201, MERCHANT.to_owned()),
        ("GET", "/v1/merchants/merchant_01k") => (200, MERCHANT.to_owned()),
        ("POST", "/v1/onboarding_links") => (
            201,
            r#"{"id":"onboarding_link_1","url":"https://onboarding.taluspay-sandbox.com/start?token=t","expires_at":"2026-12-28T00:00:00Z","merchant_id":"merchant_01k"}"#
                .to_owned(),
        ),
        _ => (404, "{}".to_owned()),
    }
}

#[tokio::test]
async fn the_client_signs_in_with_basic_auth_and_reads_the_merchant() {
    let talus = FakeTalus::start(sandbox).await;
    let merchant = talus
        .client()
        .create_merchant(&HostContact {
            email: "host@example.test".to_owned(),
            first_name: "Sam".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(merchant.id, "merchant_01k");
    assert_eq!(merchant.state(), PaymentsState::InProgress);
    let seen = &talus.seen()[0];
    assert_eq!(seen.authorization, "Basic YWNjb3VudF90ZXN0OnNrX3Rlc3Q=");
    assert_eq!(seen.body["email"], "host@example.test");
    assert_eq!(seen.body["auto_email_onboarding_first_name"], "Sam");
}

#[tokio::test]
async fn a_duplicate_email_and_a_refused_key_are_told_apart() {
    let talus = FakeTalus::start(sandbox).await;
    let taken = talus
        .client()
        .create_merchant(&HostContact {
            email: "taken@example.test".to_owned(),
            first_name: String::new(),
        })
        .await;
    assert!(matches!(taken, Err(Error::AlreadyExists)));
    let refused = FakeTalus::start(|_| (401, "{}".to_owned())).await;
    assert!(matches!(
        refused.client().merchant("merchant_01k").await,
        Err(Error::Refused)
    ));
}

#[tokio::test]
async fn merchant_ids_are_never_put_into_a_path_unchecked() {
    let talus = FakeTalus::start(sandbox).await;
    assert!(matches!(
        talus.client().merchant("../v1/webhooks").await,
        Err(Error::Refused)
    ));
    assert!(talus.seen().is_empty());
}

#[tokio::test]
async fn an_onboarding_link_must_be_https() {
    let talus = FakeTalus::start(|_| (201, r#"{"url":"http://phish.test/"}"#.to_owned())).await;
    assert!(matches!(
        talus
            .client()
            .onboarding_link("merchant_01k", "https://better-guests.com/hosting/payments")
            .await,
        Err(Error::Unavailable)
    ));
}

#[test]
fn onboarding_states_read_as_one_host_facing_state() {
    let merchant = |onboarding: &str, payments: &str, deactivated: bool| Merchant {
        id: "merchant_1".to_owned(),
        onboarding: onboarding.to_owned(),
        payments: payments.to_owned(),
        deactivated,
    };
    assert_eq!(
        merchant("IN_PROGRESS", "NOT_STARTED", false).state(),
        PaymentsState::InProgress
    );
    assert_eq!(
        merchant("READY_TO_SIGN", "NOT_STARTED", false).state(),
        PaymentsState::ReadyToSign
    );
    assert_eq!(
        merchant("KYC_IN_PROGRESS", "NOT_STARTED", false).state(),
        PaymentsState::InReview
    );
    assert_eq!(
        merchant("PENDED", "NOT_STARTED", false).state(),
        PaymentsState::NeedsAttention
    );
    assert_eq!(
        merchant("APPROVED", "ONBOARDED", false).state(),
        PaymentsState::Ready
    );
    assert_eq!(
        merchant("FAILED", "NOT_STARTED", false).state(),
        PaymentsState::Declined
    );
    assert_eq!(
        merchant("APPROVED", "ONBOARDED", true).state(),
        PaymentsState::Deactivated
    );
    assert_eq!(
        merchant("SOMETHING_NEW", "NOT_STARTED", false).state(),
        PaymentsState::InProgress
    );
}

#[derive(Default)]
struct Store {
    merchants: Mutex<HashMap<Uuid, Merchant>>,
    events: Mutex<Vec<MerchantEvent>>,
}

#[async_trait]
impl MerchantStore for Store {
    async fn merchant_for(&self, host_id: Uuid) -> Result<Option<Merchant>, Error> {
        Ok(self.merchants.lock().unwrap().get(&host_id).cloned())
    }

    async fn keep(&self, host_id: Uuid, merchant: &Merchant) -> Result<(), Error> {
        self.merchants
            .lock()
            .unwrap()
            .insert(host_id, merchant.clone());
        Ok(())
    }

    async fn record(&self, event: &MerchantEvent) -> Result<bool, Error> {
        self.events.lock().unwrap().push(event.clone());
        let mut merchants = self.merchants.lock().unwrap();
        let Some(kept) = merchants
            .values_mut()
            .find(|kept| kept.id == event.merchant.id)
        else {
            return Ok(false);
        };
        *kept = event.merchant.clone();
        Ok(true)
    }
}

struct FixedContacts(HostContact);

#[async_trait]
impl Contacts for FixedContacts {
    async fn contact(&self, _: Uuid) -> Result<HostContact, Error> {
        Ok(self.0.clone())
    }
}

const WEBHOOK_SECRET: &str = "whs_test_secret";

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_768_473_000, 0).unwrap()
}

fn service(gateway: Arc<dyn Gateway>, store: Arc<Store>, email: &str) -> PaymentsService {
    let mut service = PaymentsService::new(
        gateway,
        store,
        Arc::new(FixedContacts(HostContact {
            email: email.to_owned(),
            first_name: "Sam".to_owned(),
        })),
        WEBHOOK_SECRET,
        "https://better-guests.com/",
    );
    service.set_clock(now);
    service
}

#[tokio::test]
async fn starting_payments_creates_one_merchant_and_returns_its_onboarding_link() {
    let talus = FakeTalus::start(sandbox).await;
    let store = Arc::new(Store::default());
    let payments = service(Arc::new(talus.client()), store.clone(), "host@example.test");
    let host = Uuid::new_v4();
    assert_eq!(
        payments.status(host).await.unwrap(),
        PaymentsState::NotStarted
    );
    let first = payments.start(host).await.unwrap();
    let again = payments.start(host).await.unwrap();
    assert!(first.starts_with("https://onboarding.taluspay-sandbox.com/"));
    assert_eq!(first, again);
    let created = talus
        .seen()
        .iter()
        .filter(|seen| seen.path == "/v1/merchants")
        .count();
    assert_eq!(created, 1);
    let link = talus
        .seen()
        .into_iter()
        .find(|seen| seen.path == "/v1/onboarding_links")
        .unwrap();
    assert_eq!(link.body["merchant_id"], "merchant_01k");
    assert_eq!(
        link.body["return_url"],
        "https://better-guests.com/hosting/payments"
    );
}

#[tokio::test]
async fn a_host_without_an_email_is_asked_for_one_before_anything_is_sent() {
    let talus = FakeTalus::start(sandbox).await;
    let payments = service(Arc::new(talus.client()), Arc::new(Store::default()), "");
    assert!(matches!(
        payments.start(Uuid::new_v4()).await,
        Err(Error::ContactMissing)
    ));
    assert!(talus.seen().is_empty());
}

fn delivery(event_type: &str, onboarding: &str, payments: &str) -> Vec<u8> {
    serde_json::json!({
        "id": "evt_1",
        "created_at": 1_768_473_000_000_i64,
        "event_type": event_type,
        "api_version": "2026-08-11",
        "data": {
            "object": "merchant",
            "payload": {
                "id": "merchant_01k",
                "lead_onboarding_status": onboarding,
                "payment_onboarding_status": payments,
                "deactivated": false
            }
        }
    })
    .to_string()
    .into_bytes()
}

fn signed(body: &[u8]) -> String {
    format!(
        "sha256={}",
        signed_hooks::sign(WEBHOOK_SECRET.as_bytes(), "1768473000000", body)
    )
}

#[tokio::test]
async fn a_signed_merchant_event_moves_the_host_to_ready() {
    let store = Arc::new(Store::default());
    let host = Uuid::new_v4();
    store
        .keep(
            host,
            &Merchant {
                id: "merchant_01k".to_owned(),
                onboarding: "IN_PROGRESS".to_owned(),
                payments: "NOT_STARTED".to_owned(),
                deactivated: false,
            },
        )
        .await
        .unwrap();
    let talus = FakeTalus::start(sandbox).await;
    let payments = service(Arc::new(talus.client()), store.clone(), "host@example.test");
    let body = delivery("merchant.payments_onboarded", "APPROVED", "ONBOARDED");
    assert_eq!(
        payments
            .receive("1768473000000", &signed(&body), &body)
            .await,
        Delivery::Recorded
    );
    assert_eq!(payments.status(host).await.unwrap(), PaymentsState::Ready);
    assert_eq!(store.events.lock().unwrap()[0].sent_at, now());
}

#[tokio::test]
async fn unsigned_forged_or_replayed_events_change_nothing() {
    let store = Arc::new(Store::default());
    let talus = FakeTalus::start(sandbox).await;
    let payments = service(Arc::new(talus.client()), store.clone(), "host@example.test");
    let body = delivery("merchant.payments_onboarded", "APPROVED", "ONBOARDED");
    let tampered = delivery("merchant.payments_onboarded", "APPROVED", "ONBOARDED")
        .into_iter()
        .chain(*b" ")
        .collect::<Vec<u8>>();
    assert_eq!(
        payments.receive("1768473000000", "", &body).await,
        Delivery::Rejected(Rejection::Forged)
    );
    assert_eq!(
        payments
            .receive("1768473000000", &signed(&body), &tampered)
            .await,
        Delivery::Rejected(Rejection::Forged)
    );
    let old = "1768400000000";
    let replayed = format!(
        "sha256={}",
        signed_hooks::sign(WEBHOOK_SECRET.as_bytes(), old, &body)
    );
    assert_eq!(
        payments.receive(old, &replayed, &body).await,
        Delivery::Rejected(Rejection::Stale)
    );
    assert!(store.events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn events_about_other_objects_are_accepted_but_ignored() {
    let store = Arc::new(Store::default());
    let talus = FakeTalus::start(sandbox).await;
    let payments = service(Arc::new(talus.client()), store.clone(), "host@example.test");
    let body = br#"{"id":"evt_2","created_at":1768473000000,"event_type":"charge.paid","data":{"object":"charge","payload":{"id":"charge_1"}}}"#;
    assert_eq!(
        payments.receive("1768473000000", &signed(body), body).await,
        Delivery::Ignored
    );
    assert!(store.events.lock().unwrap().is_empty());
}

#[test]
fn settings_need_every_secret_and_default_to_the_sandbox() {
    let lookup = |values: &'static [(&'static str, &'static str)]| {
        move |key: &str| {
            values
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_owned())
                .unwrap_or_default()
        }
    };
    assert_eq!(settings_from_lookup(lookup(&[])).unwrap(), None);
    assert!(settings_from_lookup(lookup(&[("TALUS_ACCOUNT_ID", "account_1")])).is_err());
    const ALL: &[(&str, &str)] = &[
        ("TALUS_ACCOUNT_ID", "account_1"),
        ("TALUS_SECRET_KEY", "sk_1"),
        ("TALUS_WEBHOOK_SECRET", "whs_1"),
    ];
    let settings = settings_from_lookup(lookup(ALL)).unwrap().unwrap();
    assert_eq!(settings.address, SANDBOX_ADDRESS);
    assert_eq!(
        format!("{:?}", settings.credentials),
        "ApiCredentials([redacted])"
    );
    const UNSAFE_ADDRESS: &[(&str, &str)] = &[
        ("TALUS_ACCOUNT_ID", "account_1"),
        ("TALUS_SECRET_KEY", "sk_1"),
        ("TALUS_WEBHOOK_SECRET", "whs_1"),
        ("TALUS_API_URL", "http://api.taluspay.com"),
    ];
    assert!(settings_from_lookup(lookup(UNSAFE_ADDRESS)).is_err());
}

const READY: &str = r#"{"id":"merchant_01k","lead_onboarding_status":"READY_TO_SIGN","payment_onboarding_status":"NOT_STARTED","deactivated":false}"#;

const SAVED: &str = r#"{"id":"merchant_01k","lead_onboarding_status":"IN_PROGRESS","payment_onboarding_status":"NOT_STARTED","deactivated":false,"merchant":{"legal_business_name":"Sam Rivers","tin":"*****6789","tin_type":"SSN","bank_account":{"bank_name":"Chase","routing_number":"*****0021","account_number":"****4321","account_number_confirm":"****4321"},"owner_one":{"first_name":"Sam","last_name":"Rivers","ssn":"*****6789","home_address":{"address":"1 Elm St","city":"Austin","state":"TX","zip":"78701"}},"capabilities":{"x":1}},"current_sales":{"average_monthly_in_credit_card":8000,"average_ticket_value":"900"}}"#;

fn filled(seen: &Seen) -> (u16, String) {
    match (seen.method.as_str(), seen.path.as_str()) {
        ("PATCH", "/v1/merchants/merchant_01k") => (200, READY.to_owned()),
        ("GET", "/v1/merchants/merchant_01k") => (200, SAVED.to_owned()),
        _ => sandbox(seen),
    }
}

fn application() -> Application {
    let mut application = Application {
        legal_business_name: "Sam Rivers".to_owned(),
        legal_phone: "5125550100".to_owned(),
        business_type: "Sole Proprietor".to_owned(),
        tin: "123456789".to_owned(),
        tin_type: "SSN".to_owned(),
        business_established_date: "01/01/2024".to_owned(),
        ..Application::default()
    };
    application.bank_account.routing_number = "021000021".to_owned();
    application.bank_account.account_number = "000123456789".to_owned();
    application.bank_account.account_number_confirm = "000123456789".to_owned();
    application.owner_one.first_name = "Sam".to_owned();
    application.owner_one.ssn = "123456789".to_owned();
    application.owner_one.job_title = "Owner".to_owned();
    application.owner_one.date_of_birth = "02/03/1985".to_owned();
    application.main_product.website = "https://better-guests.com/".to_owned();
    application.current_sales.average_ticket_value = "900".to_owned();
    application
}

#[tokio::test]
async fn saving_the_application_sends_it_to_talus_and_moves_the_host_to_signing() {
    let talus = FakeTalus::start(filled).await;
    let store = Arc::new(Store::default());
    let payments = service(Arc::new(talus.client()), store.clone(), "host@example.test");
    let host = Uuid::new_v4();
    let state = payments.save(host, &application()).await.unwrap();
    assert_eq!(state, PaymentsState::ReadyToSign);
    assert_eq!(
        payments.status(host).await.unwrap(),
        PaymentsState::ReadyToSign
    );
    let patch = talus
        .seen()
        .into_iter()
        .find(|seen| seen.method == "PATCH")
        .unwrap();
    assert_eq!(patch.path, "/v1/merchants/merchant_01k");
    let body = &patch.body;
    assert_eq!(body["owner_one"]["ssn"], "123456789");
    assert_eq!(body["owner_one"]["holding_company"], false);
    assert_eq!(body["main_product"]["category"], "Lodging");
    assert_eq!(
        body["current_sales"]["sales_percentage"]["online_percentage"],
        "100"
    );
    assert!(body.get("owner_two").is_none());
    assert!(body.get("doing_business_as").is_none());
    assert!(body.get("capabilities").is_none());
    assert!(body["owner_one"].get("middle_name").is_none());
}

#[tokio::test]
async fn a_masked_or_mismatched_number_is_refused_before_anything_is_sent() {
    let talus = FakeTalus::start(filled).await;
    let payments = service(
        Arc::new(talus.client()),
        Arc::new(Store::default()),
        "host@example.test",
    );
    let mut masked = application();
    masked.owner_one.ssn = "*****6789".to_owned();
    assert!(matches!(
        payments.save(Uuid::new_v4(), &masked).await,
        Err(Error::Invalid(_))
    ));
    let mut mismatched = application();
    mismatched.bank_account.account_number_confirm = "000123456780".to_owned();
    assert!(matches!(
        payments.save(Uuid::new_v4(), &mismatched).await,
        Err(Error::Invalid(_))
    ));
    assert!(talus.seen().is_empty());
}

#[tokio::test]
async fn talus_validation_messages_reach_the_host_and_a_locked_application_is_named() {
    let invalid = FakeTalus::start(|_| {
        (
            400,
            r#"{"status_code":400,"error":"BadRequest","message":["tin is invalid","zip is invalid"]}"#
                .to_owned(),
        )
    })
    .await;
    match invalid
        .client()
        .update_application("merchant_01k", &serde_json::json!({}))
        .await
    {
        Err(Error::Invalid(message)) => assert_eq!(message, "tin is invalid; zip is invalid"),
        other => panic!("expected a validation message, got {other:?}"),
    }
    let locked = FakeTalus::start(|_| {
        (
            400,
            r#"{"status_code":400,"error":"LEAD_DATA_LOCKED","message":"locked"}"#.to_owned(),
        )
    })
    .await;
    assert!(matches!(
        locked
            .client()
            .update_application("merchant_01k", &serde_json::json!({}))
            .await,
        Err(Error::Locked)
    ));
}

#[tokio::test]
async fn reading_the_application_never_returns_a_secret_number() {
    let talus = FakeTalus::start(filled).await;
    let store = Arc::new(Store::default());
    let host = Uuid::new_v4();
    store
        .keep(
            host,
            &Merchant {
                id: "merchant_01k".to_owned(),
                ..Merchant::default()
            },
        )
        .await
        .unwrap();
    let payments = service(Arc::new(talus.client()), store, "host@example.test");
    let (application, on_file) = payments.application(host).await.unwrap();
    assert_eq!(application.legal_business_name, "Sam Rivers");
    assert_eq!(
        application.current_sales.average_monthly_in_credit_card,
        "8000"
    );
    assert!(application.tin.is_empty());
    assert!(application.owner_one.ssn.is_empty());
    assert!(application.bank_account.account_number.is_empty());
    assert!(application.bank_account.account_number_confirm.is_empty());
    assert_eq!(on_file.tin.as_deref(), Some("6789"));
    assert_eq!(on_file.account_number.as_deref(), Some("4321"));
    assert_eq!(on_file.ssn[0].as_deref(), Some("6789"));
    let wire = serde_json::to_string(&application).unwrap();
    assert!(!wire.contains('*'));
}

#[tokio::test]
async fn a_new_host_sees_their_name_and_email_filled_in() {
    let talus = FakeTalus::start(filled).await;
    let payments = service(
        Arc::new(talus.client()),
        Arc::new(Store::default()),
        "host@example.test",
    );
    let (application, _) = payments.application(Uuid::new_v4()).await.unwrap();
    assert_eq!(application.owner_one.first_name, "Sam");
    assert_eq!(application.main_contact_person.email, "host@example.test");
    assert!(talus.seen().is_empty());
}

#[tokio::test]
async fn a_host_asked_for_more_goes_to_the_review_page() {
    let talus = FakeTalus::start(|seen| match seen.method.as_str() {
        "GET" => (
            200,
            r#"{"id":"merchant_01k","approval_status":"PENDED_ACTION_REQUIRED","status_review_url":"https://verify.taluspay-sandbox.com/review/abc"}"#
                .to_owned(),
        ),
        _ => (404, "{}".to_owned()),
    })
    .await;
    let store = Arc::new(Store::default());
    let host = Uuid::new_v4();
    store
        .keep(
            host,
            &Merchant {
                id: "merchant_01k".to_owned(),
                onboarding: "PENDED".to_owned(),
                ..Merchant::default()
            },
        )
        .await
        .unwrap();
    let payments = service(Arc::new(talus.client()), store, "host@example.test");
    assert_eq!(
        payments.start(host).await.unwrap(),
        "https://verify.taluspay-sandbox.com/review/abc"
    );
}

#[tokio::test]
async fn a_merchant_event_is_saved_and_an_older_one_does_not_undo_it() {
    let Some(pool) = crate::testing::pool().await else {
        return;
    };
    let host = crate::testing::signed_up_account(&pool).await;
    let store = PostgresMerchantStore::new(pool);
    let merchant = |onboarding: &str| Merchant {
        id: format!("merchant_{host}"),
        onboarding: onboarding.to_owned(),
        ..Merchant::default()
    };
    store.keep(host, &merchant("IN_PROGRESS")).await.unwrap();
    let event = |onboarding: &str, sent_at| MerchantEvent {
        merchant: merchant(onboarding),
        sent_at,
    };
    assert!(store.record(&event("APPROVED", now())).await.unwrap());
    let earlier = now() - chrono::TimeDelta::minutes(1);
    assert!(!store.record(&event("PENDED", earlier)).await.unwrap());
    let kept = store.merchant_for(host).await.unwrap().unwrap();
    assert_eq!(kept.onboarding, "APPROVED");
}
