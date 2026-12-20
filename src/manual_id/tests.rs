use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use tower::ServiceExt;

use super::*;
use crate::testing;
use crate::verification::{CompletedReader, PostgresVerificationStore};
use crate::web::CurrentUser;

#[derive(Default)]
struct FakeStore {
    requests: Mutex<HashMap<Uuid, String>>,
    verified: Mutex<HashMap<Uuid, (Uuid, String)>>,
}

#[async_trait]
impl Store for FakeStore {
    async fn request(&self, account_id: Uuid, issuer: &str, _: DateTime<Utc>) -> Result<(), Error> {
        self.requests
            .lock()
            .unwrap()
            .entry(account_id)
            .or_insert_with(|| issuer.to_owned());
        Ok(())
    }

    async fn open(&self, _: Uuid) -> Result<Vec<Request>, Error> {
        let verified = self.verified.lock().unwrap();
        Ok(self
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(account_id, _)| !verified.contains_key(account_id))
            .map(|(account_id, issuer)| Request {
                account_id: *account_id,
                issuer: issuer.clone(),
                ..Request::default()
            })
            .collect())
    }

    async fn verify(
        &self,
        admin_id: Uuid,
        account_id: Uuid,
        reference: &str,
        _: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut verified = self.verified.lock().unwrap();
        if !self.requests.lock().unwrap().contains_key(&account_id)
            || verified.contains_key(&account_id)
        {
            return Err(Error::NotFound);
        }
        verified.insert(account_id, (admin_id, reference.to_owned()));
        Ok(())
    }
}

struct OneAdmin(Uuid);

#[async_trait]
impl AdminChecker for OneAdmin {
    async fn is_admin(&self, account_id: Uuid) -> Result<bool, BoxError> {
        Ok(account_id == self.0)
    }
}

struct FakeEmails(&'static str);

#[async_trait]
impl EmailLookup for FakeEmails {
    async fn verified_email(&self, _: Uuid) -> Result<String, BoxError> {
        Ok(self.0.to_owned())
    }
}

struct Fixture {
    service: Arc<ManualIdService>,
    store: Arc<FakeStore>,
    admin: Uuid,
}

fn fixture() -> Fixture {
    let admin = Uuid::new_v4();
    let store = Arc::new(FakeStore::default());
    let service = Arc::new(ManualIdService::new(
        store.clone(),
        Arc::new(OneAdmin(admin)),
        Arc::new(FakeEmails("guest@example.test")),
    ));
    Fixture {
        service,
        store,
        admin,
    }
}

#[tokio::test]
async fn only_new_hampshire_and_rhode_island_can_ask_for_a_manual_check() {
    let fixture = fixture();
    for issuer in ["NH", "ri", " NH "] {
        fixture.service.ask(Uuid::new_v4(), issuer).await.unwrap();
    }
    for issuer in ["TX", "CA", "", "NHX"] {
        let refused = fixture.service.ask(Uuid::new_v4(), issuer).await;
        assert!(matches!(refused, Err(Error::NotPassportOnly)), "{issuer:?}");
    }
    assert_eq!(fixture.store.requests.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn the_team_verifies_an_open_request_with_a_marked_pass() {
    let fixture = fixture();
    let guest = Uuid::new_v4();
    fixture.service.ask(guest, "RI").await.unwrap();
    let open = fixture.service.open(fixture.admin).await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].email, "guest@example.test");
    fixture.service.verify(fixture.admin, guest).await.unwrap();
    let (verifier, reference) = fixture.store.verified.lock().unwrap()[&guest].clone();
    assert!(reference.starts_with(PASS_PREFIX));
    assert_eq!(reference.len(), PASS_PREFIX.len() + 32);
    assert_eq!(verifier, fixture.admin);
    assert!(matches!(
        fixture.service.verify(fixture.admin, guest).await,
        Err(Error::NotFound)
    ));
}

#[tokio::test]
async fn only_the_team_can_see_or_verify_requests() {
    let fixture = fixture();
    let guest = Uuid::new_v4();
    fixture.service.ask(guest, "NH").await.unwrap();
    assert!(matches!(
        fixture.service.open(guest).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        fixture.service.verify(guest, guest).await,
        Err(Error::NotFound)
    ));
    assert!(fixture.store.verified.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_team_member_cannot_verify_their_own_check() {
    let fixture = fixture();
    fixture.service.ask(fixture.admin, "NH").await.unwrap();
    assert!(matches!(
        fixture.service.verify(fixture.admin, fixture.admin).await,
        Err(Error::OwnCheck)
    ));
    assert!(fixture.store.verified.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_team_cannot_verify_someone_who_never_asked() {
    let fixture = fixture();
    assert!(matches!(
        fixture.service.verify(fixture.admin, Uuid::new_v4()).await,
        Err(Error::NotFound)
    ));
    assert!(fixture.store.verified.lock().unwrap().is_empty());
}

async fn call(user: Uuid, fixture: &Fixture, uri: &str, body: &'static str) -> Response {
    let mut request = HttpRequest::post(uri).body(Body::from(body)).unwrap();
    request.extensions_mut().insert(CurrentUser(user));
    Router::new()
        .route("/manual-check", post(ask_manual_check))
        .route(
            "/manual-checks/{account_id}/verify",
            post(verify_manual_check),
        )
        .with_state(fixture.service.clone())
        .oneshot(request)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_routes_answer_as_before() {
    let fixture = fixture();
    let guest = Uuid::new_v4();
    for body in ["{}{}", r#"{"state":"NH"}"#, "[]", ""] {
        let response = call(guest, &fixture, "/manual-check", body).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
    }
    let accepted = call(guest, &fixture, "/manual-check", r#"{"issuer":"NH"}"#).await;
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    let missing = call(fixture.admin, &fixture, "/manual-checks/nope/verify", "").await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let uri = format!("/manual-checks/{guest}/verify");
    let verified = call(fixture.admin, &fixture, &uri, "").await;
    assert_eq!(verified.status(), StatusCode::NO_CONTENT);
    assert_eq!(verified.headers()[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn a_manual_check_is_seen_and_passed_only_by_the_team() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let Some(superuser) = testing::superuser_pool().await else {
        return;
    };
    let guest = testing::signed_up_account(&pool).await;
    let other = testing::signed_up_account(&pool).await;
    let admin = testing::signed_up_account(&pool).await;
    sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
        .bind(admin)
        .bind(format!("{admin}@example.test"))
        .execute(&superuser)
        .await
        .unwrap();

    let store = Arc::new(PostgresManualIdStore::new(pool.clone()));
    let passes = Arc::new(PostgresVerificationStore::new(pool.clone()));
    let service = ManualIdService::new(
        store.clone(),
        testing::proof_service(pool.clone()),
        Arc::new(FakeEmails("")),
    );

    service.ask(guest, "NH").await.unwrap();
    service.ask(guest, "NH").await.unwrap();

    assert!(store.open(other).await.unwrap().is_empty());
    assert!(matches!(
        store
            .verify(guest, guest, "manual_call_x", Utc::now())
            .await,
        Err(Error::NotFound)
    ));

    let open = service.open(admin).await.unwrap();
    assert!(
        open.iter()
            .any(|request| request.account_id == guest && request.issuer == "NH")
    );

    assert!(passes.latest_completed(guest).await.unwrap().is_none());
    service.verify(admin, guest).await.unwrap();
    assert!(passes.latest_completed(guest).await.unwrap().is_some());
    let reference: String = sqlx::query_scalar(
        "SELECT persona_inquiry_id FROM app.identity_verifications WHERE account_id = $1",
    )
    .bind(guest)
    .fetch_one(&superuser)
    .await
    .unwrap();
    assert!(reference.starts_with(PASS_PREFIX), "{reference}");
    assert!(matches!(
        service.verify(admin, guest).await,
        Err(Error::NotFound)
    ));

    sqlx::query("DELETE FROM app.admin_accounts WHERE account_id = $1")
        .bind(admin)
        .execute(&superuser)
        .await
        .unwrap();
}

#[tokio::test]
async fn two_team_members_verifying_at_once_record_one_pass() {
    let (Some(pool), Some(superuser)) = (testing::pool().await, testing::superuser_pool().await)
    else {
        return;
    };
    let guest = testing::signed_up_account(&pool).await;
    let mut admins = Vec::new();
    for _ in 0..6 {
        let admin = testing::signed_up_account(&pool).await;
        sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
            .bind(admin)
            .bind(format!("{admin}@example.test"))
            .execute(&superuser)
            .await
            .unwrap();
        admins.push(admin);
    }
    let service = ManualIdService::new(
        Arc::new(PostgresManualIdStore::new(pool.clone())),
        testing::proof_service(pool.clone()),
        Arc::new(FakeEmails("")),
    );
    service.ask(guest, "NH").await.unwrap();

    let outcomes =
        futures_util::future::join_all(admins.iter().map(|admin| service.verify(*admin, guest)))
            .await;

    let passes: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.identity_verifications WHERE account_id = $1")
            .bind(guest)
            .fetch_one(&superuser)
            .await
            .unwrap();
    for admin in &admins {
        sqlx::query("DELETE FROM app.admin_accounts WHERE account_id = $1")
            .bind(admin)
            .execute(&superuser)
            .await
            .unwrap();
    }
    assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
    assert_eq!(passes, 1);
}
