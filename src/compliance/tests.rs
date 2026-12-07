use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::middleware::from_fn_with_state;
use axum::routing::{get, post};
use chrono::{DateTime, TimeZone};
use tower::ServiceExt;

use super::*;
use crate::testing;
use crate::web::CurrentUser;

#[derive(Default)]
struct MemoryStore {
    ages: Mutex<Vec<NaiveDate>>,
    consents: Mutex<Vec<Consent>>,
}

#[async_trait]
impl Store for MemoryStore {
    async fn save_age(&self, _: Uuid, birth: NaiveDate) -> Result<(), Error> {
        self.ages.lock().unwrap().push(birth);
        Ok(())
    }

    async fn has_age(&self, _: Uuid) -> Result<bool, Error> {
        Ok(!self.ages.lock().unwrap().is_empty())
    }

    async fn save_consent(&self, consent: &Consent) -> Result<(), Error> {
        self.consents.lock().unwrap().push(consent.clone());
        Ok(())
    }

    async fn has_consent(&self, _: Uuid, kind: &str) -> Result<bool, Error> {
        Ok(self
            .consents
            .lock()
            .unwrap()
            .iter()
            .any(|consent| consent.kind == kind))
    }
}

fn today() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap()
}

fn service() -> (Arc<ComplianceService>, Arc<MemoryStore>) {
    let store = Arc::new(MemoryStore::default());
    (
        Arc::new(ComplianceService::with_clock(store.clone(), today)),
        store,
    )
}

fn app(service: Arc<ComplianceService>) -> Router {
    let guarded = Router::new()
        .route("/guarded", get(|| async { "in" }))
        .layer(from_fn_with_state(service.clone(), require_adult));
    Router::new()
        .route("/age", post(confirm_age))
        .route("/consents", post(grant_consent))
        .with_state(service)
        .merge(guarded)
}

async fn send(app: &Router, method: &str, path: &str, body: &str) -> (u16, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    request
        .extensions_mut()
        .insert(CurrentUser(Uuid::from_u128(1)));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn a_minor_is_refused_and_their_birth_date_is_never_stored() {
    let (service, store) = service();
    let app = app(service);
    let (status, body) = send(&app, "POST", "/age", r#"{"date_of_birth":"2008-06-16"}"#).await;
    assert_eq!(status, 403);
    assert!(body.contains(CODE_UNDERAGE));
    assert!(store.ages.lock().unwrap().is_empty());
    let (status, body) = send(&app, "GET", "/guarded", "").await;
    assert_eq!(status, 403);
    assert!(body.contains(CODE_AGE_CONFIRMATION_REQUIRED));
    assert_eq!(
        send(&app, "POST", "/age", r#"{"date_of_birth":"2008-06-15"}"#)
            .await
            .0,
        204
    );
    assert_eq!(send(&app, "GET", "/guarded", "").await.0, 200);
}

#[tokio::test]
async fn unreadable_or_impossible_dates_are_400() {
    let (service, _) = service();
    let app = app(service);
    for body in [
        "not json",
        r#"{"date_of_birth":"2000-1-1"}"#,
        r#"{"date_of_birth":"1899-01-01"}"#,
        r#"{"date_of_birth":"2030-01-01"}"#,
        r#"{"date_of_birth":"1990-02-30"}"#,
        r#"{"date_of_birth":"yesterday"}"#,
        r#"{"date_of_birth":""}"#,
        r#"{"date_of_birth":"2000-01-01","extra":1}"#,
        r#"{"date_of_birth":"2000-01-01"} {}"#,
    ] {
        assert_eq!(send(&app, "POST", "/age", body).await.0, 400, "{body}");
    }
}

#[tokio::test]
async fn only_a_known_consent_with_a_version_is_recorded() {
    let (service, store) = service();
    let app = app(service);
    for body in [
        r#"{"kind":"other","policy_version":"1"}"#,
        r#"{"kind":"biometric","policy_version":""}"#,
        r#"{"kind":"biometric","policy_version":"12345678901234567890123456789012345678901"}"#,
    ] {
        assert_eq!(send(&app, "POST", "/consents", body).await.0, 400, "{body}");
    }
    let good = r#"{"kind":"biometric","policy_version":"2026-01"}"#;
    assert_eq!(send(&app, "POST", "/consents", good).await.0, 204);
    assert_eq!(store.consents.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_anonymous_request_never_reaches_an_adults_only_route() {
    let (service, _) = service();
    let request = Request::builder()
        .uri("/guarded")
        .body(Body::empty())
        .unwrap();
    let response = app(service).oneshot(request).await.unwrap();
    assert_eq!(response.status().as_u16(), 401);
}

#[tokio::test]
async fn age_and_consent_survive_a_round_trip_through_the_database() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let account = testing::signed_up_account(&pool).await;
    let service = ComplianceService::new(Arc::new(PostgresComplianceStore::new(pool)));
    let before = service.status(account).await.unwrap();
    assert!(!before.adult_confirmed && !before.biometric_consent);
    service.confirm_age(account, "1990-04-02").await.unwrap();
    service
        .grant_consent(account, CONSENT_BIOMETRIC, "2026-01")
        .await
        .unwrap();
    service
        .grant_consent(account, CONSENT_BIOMETRIC, "2026-01")
        .await
        .unwrap();
    let after = service.status(account).await.unwrap();
    assert!(after.adult_confirmed && after.biometric_consent);
}
