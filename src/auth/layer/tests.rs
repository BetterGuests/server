use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::middleware::from_fn_with_state;
use axum::routing::get;
use tower::ServiceExt;

use super::*;
use crate::accounts::Identity;
use crate::auth::{
    AccountProvisioner, BanChecker, BoxError, ClerkIdentity, DeletionChecker, TokenVerifier,
};
use crate::web::MaybeUser;

const ACCOUNT: Uuid = Uuid::from_u128(7);

struct Verifier;

#[async_trait]
impl TokenVerifier for Verifier {
    async fn verify(&self, token: &str) -> Result<ClerkIdentity, BoxError> {
        if token == "good" {
            return Ok(ClerkIdentity {
                user_id: "user_a".into(),
                original_user_id: String::new(),
            });
        }
        Err("bad token".into())
    }
}

struct Provisioner(bool);

#[async_trait]
impl AccountProvisioner for Provisioner {
    async fn ensure_account(&self, _: &Identity) -> Result<Uuid, BoxError> {
        if self.0 {
            Ok(ACCOUNT)
        } else {
            Err("database down".into())
        }
    }
}

struct Banned(Option<bool>);

#[async_trait]
impl BanChecker for Banned {
    async fn is_banned(&self, _: Uuid) -> Result<bool, BoxError> {
        self.0.ok_or_else(|| "database down".into())
    }
}

struct Deleted;

#[async_trait]
impl DeletionChecker for Deleted {
    async fn is_deleted(&self, _: Uuid) -> Result<bool, BoxError> {
        Ok(true)
    }
}

fn service(provisions: bool) -> AuthService {
    AuthService::new(Arc::new(Verifier), Arc::new(Provisioner(provisions)))
}

async fn call(service: AuthService, optional: bool, token: Option<&str>) -> (u16, String, String) {
    let auth = Authenticator::new(Arc::new(service));
    let router = Router::new().route(
        "/",
        get(|MaybeUser(user): MaybeUser| async move {
            user.map(|id| id.to_string()).unwrap_or_default()
        }),
    );
    let router = if optional {
        router.layer(from_fn_with_state(auth, optional_sign_in))
    } else {
        router.layer(from_fn_with_state(auth, require_sign_in))
    };
    let mut request = Request::builder().uri("/");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = router
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let cache = response
        .headers()
        .get(header::CACHE_CONTROL)
        .map(|value| value.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, cache, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn a_signed_in_answer_names_the_account_and_is_never_shared() {
    let (status, cache, body) = call(service(true), false, Some("good")).await;
    assert_eq!((status, cache.as_str()), (200, "private, no-store"));
    assert_eq!(body, ACCOUNT.to_string());
}

#[tokio::test]
async fn bad_or_missing_tokens_and_deleted_accounts_are_refused() {
    assert_eq!(call(service(true), false, None).await.0, 401);
    assert_eq!(call(service(true), false, Some("bad")).await.0, 401);
    let deleted = service(true).with_deletions(Arc::new(Deleted));
    assert_eq!(call(deleted, false, Some("good")).await.0, 401);
}

#[tokio::test]
async fn server_failures_are_500_and_let_nobody_in() {
    assert_eq!(call(service(false), false, Some("good")).await.0, 500);
    assert_eq!(call(service(false), true, Some("good")).await.0, 500);
    let unchecked = service(true).with_bans(Arc::new(Banned(None)));
    assert_eq!(call(unchecked, false, Some("good")).await.0, 500);
}

#[tokio::test]
async fn a_banned_account_is_told_why() {
    let banned = service(true).with_bans(Arc::new(Banned(Some(true))));
    let (status, _, body) = call(banned, false, Some("good")).await;
    assert_eq!(status, 403);
    assert!(body.contains("account_banned"));
}

#[tokio::test]
async fn optional_sign_in_lets_strangers_through() {
    for token in [None, Some("bad")] {
        let (status, _, body) = call(service(true), true, token).await;
        assert_eq!((status, body.as_str()), (200, ""));
    }
    assert_eq!(
        call(service(true), true, Some("good")).await.2,
        ACCOUNT.to_string()
    );
}

#[tokio::test]
async fn an_agent_token_is_refused_outside_its_allowlist() {
    assert_eq!(call(service(true), false, Some("bgat_x")).await.0, 403);
}

#[test]
fn an_agent_can_only_book_through_the_booking_tool() {
    let auth = Authenticator::new(Arc::new(service(true))).with_agent_allowlist(|_, _| true);
    let request = |method: &str| {
        Request::builder()
            .method(method)
            .uri("/api/v1/bookings")
            .header(header::AUTHORIZATION, "Bearer bgat_x")
            .body(Body::empty())
            .unwrap()
    };
    assert!(auth.agent_refused(&request("POST")));
    assert!(!auth.agent_refused(&request("GET")));
    let mut from_tool = request("POST");
    from_tool.extensions_mut().insert(FromAgentTool);
    assert!(!auth.agent_refused(&from_tool));
}
