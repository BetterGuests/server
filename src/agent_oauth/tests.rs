use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::middleware::from_fn_with_state;
use axum::routing::{delete, get, post};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use super::go_url::{GoUrl, QueryValues};
use super::*;
use crate::accounts::Identity;
use crate::auth::{
    AccountProvisioner, AuthService, Authenticator, BoxError, ClerkIdentity, TokenVerifier,
    require_sign_in,
};
use crate::testing;
use crate::web::CurrentUser;

#[derive(Default)]
struct Memory {
    clients: HashMap<String, Client>,
    codes: HashMap<String, CodeRecord>,
    used: HashSet<String>,
    tokens: HashMap<String, TokenRecord>,
    revoked: HashSet<String>,
}

#[derive(Default)]
struct MemoryStore(Mutex<Memory>);

impl MemoryStore {
    fn memory(&self) -> std::sync::MutexGuard<'_, Memory> {
        self.0.lock().unwrap()
    }
}

#[async_trait]
impl Store for MemoryStore {
    async fn create_client(&self, client: &Client) -> Result<(), Error> {
        self.memory()
            .clients
            .insert(client.id.clone(), client.clone());
        Ok(())
    }

    async fn client(&self, id: &str) -> Result<Client, Error> {
        self.memory()
            .clients
            .get(id)
            .cloned()
            .ok_or(Error::NotFound)
    }

    async fn save_code(&self, code: &CodeRecord) -> Result<(), Error> {
        self.memory().codes.insert(code.hash.clone(), code.clone());
        Ok(())
    }

    async fn consume_code(&self, hash: &str, now: DateTime<Utc>) -> Result<CodeRecord, Error> {
        let mut memory = self.memory();
        let code = memory.codes.get(hash).cloned().ok_or(Error::NotFound)?;
        if now > code.expires_at || !memory.used.insert(hash.to_owned()) {
            return Err(Error::NotFound);
        }
        Ok(code)
    }

    async fn save_token(&self, token: &TokenRecord) -> Result<(), Error> {
        self.memory()
            .tokens
            .insert(token.hash.clone(), token.clone());
        Ok(())
    }

    async fn token(&self, hash: &str, now: DateTime<Utc>) -> Result<TokenRecord, Error> {
        let memory = self.memory();
        memory
            .tokens
            .get(hash)
            .filter(|token| !memory.revoked.contains(hash) && now <= token.expires_at)
            .cloned()
            .ok_or(Error::NotFound)
    }

    async fn consume_refresh(&self, hash: &str, now: DateTime<Utc>) -> Result<TokenRecord, Error> {
        let mut memory = self.memory();
        let token = memory
            .tokens
            .get(hash)
            .filter(|token| token.kind == "refresh" && now <= token.expires_at)
            .cloned()
            .ok_or(Error::NotFound)?;
        if !memory.revoked.insert(hash.to_owned()) {
            return Err(Error::NotFound);
        }
        Ok(token)
    }

    async fn revoke_family_of(&self, hash: &str, _: DateTime<Utc>) -> Result<(), Error> {
        let mut memory = self.memory();
        let Some(family) = memory.tokens.get(hash).map(|token| token.family_id) else {
            return Ok(());
        };
        let members: Vec<String> = memory
            .tokens
            .values()
            .filter(|token| token.family_id == family)
            .map(|token| token.hash.clone())
            .collect();
        memory.revoked.extend(members);
        Ok(())
    }

    async fn touch(&self, _: &str, _: DateTime<Utc>) -> Result<(), Error> {
        Ok(())
    }

    async fn connections(
        &self,
        account_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<Vec<Connection>, Error> {
        let memory = self.memory();
        let mut seen = HashSet::new();
        Ok(memory
            .tokens
            .values()
            .filter(|token| {
                token.account_id == account_id
                    && token.kind == "refresh"
                    && !memory.revoked.contains(&token.hash)
                    && now < token.expires_at
                    && seen.insert(token.client_id.clone())
            })
            .map(|token| Connection {
                client_id: token.client_id.clone(),
                name: memory.clients[&token.client_id].name.clone(),
                last_used_at: None,
                expires_at: token.expires_at,
            })
            .collect())
    }

    async fn revoke_client(
        &self,
        account_id: Uuid,
        client_id: &str,
        _: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut memory = self.memory();
        let held: Vec<String> = memory
            .tokens
            .values()
            .filter(|token| token.account_id == account_id && token.client_id == client_id)
            .map(|token| token.hash.clone())
            .collect();
        memory.revoked.extend(held);
        Ok(())
    }

    async fn delete_account(&self, account_id: Uuid) -> Result<(), Error> {
        self.memory()
            .tokens
            .retain(|_, token| token.account_id != account_id);
        Ok(())
    }
}

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const REDIRECT: &str = "https://chatgpt.com/cb";

fn challenge() -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()))
}

fn request_for(client: &Client) -> AuthorizeRequest {
    AuthorizeRequest {
        client_id: client.id.clone(),
        redirect_uri: client.redirect_uris[0].clone(),
        code_challenge: challenge(),
        code_challenge_method: "S256".into(),
        response_type: "code".into(),
    }
}

async fn setup() -> (Arc<AgentOAuthService>, Client, AuthorizeRequest) {
    let service = Arc::new(AgentOAuthService::new(Arc::new(MemoryStore::default())));
    let client = service
        .register_client("ChatGPT", vec![REDIRECT.into()])
        .await
        .unwrap();
    let request = request_for(&client);
    (service, client, request)
}

#[tokio::test]
async fn full_flow_and_single_use_code() {
    let (service, client, request) = setup().await;
    let account = Uuid::new_v4();
    let code = service.approve(account, &request).await.unwrap();
    let tokens = service
        .exchange_code(&client.id, &code, &request.redirect_uri, VERIFIER)
        .await
        .unwrap();
    assert_eq!(tokens.expires_in, 3600);
    assert!(tokens.access_token.starts_with("bgat_"));
    assert!(tokens.refresh_token.starts_with("bgrt_"));
    assert_eq!(
        service
            .account_for_token(&tokens.access_token)
            .await
            .unwrap(),
        account
    );
    assert!(
        service
            .exchange_code(&client.id, &code, &request.redirect_uri, VERIFIER)
            .await
            .is_err(),
        "code worked twice"
    );
    let next = service
        .refresh(&client.id, &tokens.refresh_token)
        .await
        .unwrap();
    assert!(
        service
            .refresh(&client.id, &tokens.refresh_token)
            .await
            .is_err(),
        "refresh token reused"
    );
    assert!(
        service.account_for_token(&next.access_token).await.is_err(),
        "access token survived a refresh-token replay"
    );
    assert!(
        service
            .account_for_token(&next.refresh_token)
            .await
            .is_err(),
        "refresh token accepted as access token"
    );
}

#[tokio::test]
async fn pkce_and_redirect_are_enforced() {
    let (service, client, request) = setup().await;
    let code = service.approve(Uuid::new_v4(), &request).await.unwrap();
    assert!(
        service
            .exchange_code(
                &client.id,
                &code,
                &request.redirect_uri,
                "wrong-verifier-wrong-verifier-wrong-verifier-123"
            )
            .await
            .is_err(),
        "wrong verifier accepted"
    );
    let unregistered = AuthorizeRequest {
        redirect_uri: "https://evil.example/cb".into(),
        ..request.clone()
    };
    assert!(service.validate(&unregistered).await.is_err());
    let plain = AuthorizeRequest {
        code_challenge_method: "plain".into(),
        ..request.clone()
    };
    assert!(service.validate(&plain).await.is_err());
    assert!(
        service
            .register_client("x", vec!["http://evil.example/cb".into()])
            .await
            .is_err(),
        "http redirect registered"
    );
}

#[tokio::test]
async fn redirect_uris_are_judged_like_the_previous_server() {
    let (service, _, _) = setup().await;
    for accepted in [
        "https://claude.ai/api/mcp/auth_callback",
        "HTTPS://example.com/cb",
        "https://example.com/cb#",
        "https://example.com:8443/cb?x=1",
        "http://localhost:3000/cb",
        "http://127.0.0.1/cb",
        "https://[::1]:9/cb",
    ] {
        assert!(
            service
                .register_client("x", vec![accepted.into()])
                .await
                .is_ok(),
            "{accepted} refused"
        );
    }
    for refused in [
        "",
        "/cb",
        "example.com/cb",
        "https:example.com",
        "https:///cb",
        "https://user@example.com/cb",
        "https://example.com/cb#frag",
        "http://localhost.evil.example/cb",
        "http://127.0.0.2/cb",
        "http://[::1]/cb",
        "ftp://example.com",
        "myapp://callback",
        "https://exa mple.com/cb",
        "https://example.com:abc/cb",
        "https://example.com:1:2/cb",
        "https://ex%41mple.com/cb",
        "https://example.com/%zz",
        "https://example.com\\@evil.example/cb",
        "https://example.com/\ncb",
        "https://[127.0.0.1]/cb",
    ] {
        assert!(
            service
                .register_client("x", vec![refused.into()])
                .await
                .is_err(),
            "{refused:?} accepted"
        );
    }
    let six = vec![REDIRECT.to_owned(); 6];
    assert!(service.register_client("x", six).await.is_err());
    assert!(service.register_client("x", Vec::new()).await.is_err());
    assert!(
        service
            .register_client("  ", vec![REDIRECT.into()])
            .await
            .is_err()
    );
    assert!(
        service
            .register_client(&"n".repeat(101), vec![REDIRECT.into()])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_code_challenge_must_be_between_43_and_128_bytes() {
    let (service, _, request) = setup().await;
    for (length, allowed) in [(42, false), (43, true), (128, true), (129, false)] {
        let sized = AuthorizeRequest {
            code_challenge: "a".repeat(length),
            ..request.clone()
        };
        assert_eq!(service.validate(&sized).await.is_ok(), allowed, "{length}");
    }
}

#[tokio::test]
async fn codes_expire_after_five_minutes_and_are_spent_by_a_wrong_attempt() {
    let store = Arc::new(MemoryStore::default());
    let issuing = AgentOAuthService::new(store.clone());
    let client = issuing
        .register_client("x", vec![REDIRECT.into()])
        .await
        .unwrap();
    let request = request_for(&client);
    let code = issuing.approve(Uuid::new_v4(), &request).await.unwrap();
    let late =
        AgentOAuthService::with_clock(store, || Utc::now() + std::time::Duration::from_secs(301));
    assert!(
        late.exchange_code(&client.id, &code, REDIRECT, VERIFIER)
            .await
            .is_err()
    );

    let code = issuing.approve(Uuid::new_v4(), &request).await.unwrap();
    assert!(
        issuing
            .exchange_code("bgc_other", &code, REDIRECT, VERIFIER)
            .await
            .is_err()
    );
    assert!(
        issuing
            .exchange_code(&client.id, &code, REDIRECT, VERIFIER)
            .await
            .is_err()
    );
}

#[test]
fn agent_allowlist() {
    let id = "/api/v1/listings/123e4567-e89b-12d3-a456-426614174000";
    let quote = format!("{id}/quote");
    let calendar = format!("{id}/calendar-sync");
    for (method, path, wanted) in [
        ("GET", "/api/v1/listings/search", true),
        ("GET", id, true),
        ("GET", quote.as_str(), true),
        ("POST", "/api/v1/bookings", true),
        ("GET", "/api/v1/bookings", true),
        ("GET", "/api/v1/bookings/abc", true),
        ("POST", "/api/v1/bookings/abc/cancel", false),
        ("POST", "/api/v1/bookings/abc/cancellation", false),
        ("GET", calendar.as_str(), false),
        ("POST", "/api/v1/listings", false),
        ("DELETE", id, false),
        ("POST", "/api/v1/oauth/consent", false),
        ("GET", "/api/v1/messages", false),
        ("GET", "/api/v1/listings/", false),
        ("GET", "/api/v1/bookings/", false),
        ("GET", "/api/v1/bookings/abc%2Fcancel", false),
        ("HEAD", "/api/v1/bookings", false),
    ] {
        assert_eq!(allowed_for_agent(method, path), wanted, "{method} {path}");
    }
}

#[tokio::test]
async fn replayed_refresh_token_ends_the_whole_connection() {
    let (service, client, request) = setup().await;
    let code = service.approve(Uuid::new_v4(), &request).await.unwrap();
    let first = service
        .exchange_code(&client.id, &code, &request.redirect_uri, VERIFIER)
        .await
        .unwrap();
    let second = service
        .refresh(&client.id, &first.refresh_token)
        .await
        .unwrap();
    assert!(
        service
            .refresh(&client.id, &first.refresh_token)
            .await
            .is_err(),
        "replay accepted"
    );
    assert!(
        service
            .account_for_token(&second.access_token)
            .await
            .is_err()
    );
    assert!(
        service
            .refresh(&client.id, &second.refresh_token)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn connections_list_and_disconnect() {
    let (service, client, request) = setup().await;
    let account = Uuid::new_v4();
    let code = service.approve(account, &request).await.unwrap();
    let tokens = service
        .exchange_code(&client.id, &code, &request.redirect_uri, VERIFIER)
        .await
        .unwrap();
    let list = service.connections(account).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "ChatGPT");
    assert!(
        service
            .connections(Uuid::new_v4())
            .await
            .unwrap()
            .is_empty(),
        "another guest sees this connection"
    );
    service.disconnect(account, &client.id).await.unwrap();
    assert!(
        service
            .account_for_token(&tokens.access_token)
            .await
            .is_err()
    );
    assert!(service.connections(account).await.unwrap().is_empty());
}

#[tokio::test]
async fn postgres_flow_single_use_and_refresh_rotation() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let service = AgentOAuthService::new(Arc::new(PostgresOAuthStore::new(pool.clone())));
    let account = testing::signed_up_account(&pool).await;
    let client = service
        .register_client(
            "Claude",
            vec!["https://claude.ai/api/mcp/auth_callback".into()],
        )
        .await
        .unwrap();
    let request = request_for(&client);
    let code = service.approve(account, &request).await.unwrap();
    let tokens = service
        .exchange_code(&client.id, &code, &request.redirect_uri, VERIFIER)
        .await
        .unwrap();
    assert_eq!(
        service
            .account_for_token(&tokens.access_token)
            .await
            .unwrap(),
        account
    );
    assert!(
        service
            .exchange_code(&client.id, &code, &request.redirect_uri, VERIFIER)
            .await
            .is_err(),
        "code reused"
    );
    let list = service.connections(account).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "Claude");
    assert!(list[0].last_used_at.is_some(), "last use not recorded");
    let second = service
        .refresh(&client.id, &tokens.refresh_token)
        .await
        .unwrap();
    assert!(
        service
            .refresh(&client.id, &tokens.refresh_token)
            .await
            .is_err(),
        "refresh token reused"
    );
    assert!(
        service
            .account_for_token(&second.access_token)
            .await
            .is_err()
    );
    assert!(service.connections(account).await.unwrap().is_empty());

    let code = service.approve(account, &request).await.unwrap();
    let again = service
        .exchange_code(&client.id, &code, &request.redirect_uri, VERIFIER)
        .await
        .unwrap();
    service.disconnect(account, &client.id).await.unwrap();
    assert!(
        service
            .account_for_token(&again.access_token)
            .await
            .is_err()
    );
    let unused = service.approve(account, &request).await.unwrap();
    service.disconnect(account, &client.id).await.unwrap();
    assert!(
        service
            .exchange_code(&client.id, &unused, &request.redirect_uri, VERIFIER)
            .await
            .is_err(),
        "a code issued before disconnect still connects the app"
    );
    service.forget_account(account).await.unwrap();
}

fn app(server: Arc<OAuthServer>) -> Router {
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(protected_resource),
        )
        .route("/oauth/register", post(register))
        .route("/oauth/authorize", get(authorize))
        .route("/oauth/token", post(token))
        .route("/describe", get(describe))
        .route("/consent", post(consent))
        .route("/connections", get(connections))
        .route("/connections/{client_id}", delete(disconnect))
        .with_state(server)
}

struct Answer {
    status: u16,
    headers: axum::http::HeaderMap,
    body: String,
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    content_type: &str,
    body: &str,
    account: Option<Uuid>,
) -> Answer {
    let mut builder = Request::builder().method(method).uri(path);
    if !content_type.is_empty() {
        builder = builder.header("content-type", content_type);
    }
    let mut request = builder.body(Body::from(body.to_owned())).unwrap();
    if let Some(account) = account {
        request.extensions_mut().insert(CurrentUser(account));
    }
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    Answer {
        status,
        headers,
        body: String::from_utf8(bytes.to_vec()).unwrap(),
    }
}

#[tokio::test]
async fn the_whole_sign_in_works_over_http() {
    let (service, _, _) = setup().await;
    let server = Arc::new(OAuthServer::new(
        service,
        "https://api.example/",
        "https://web.example//",
    ));
    assert_eq!(
        server.resource_metadata_url(),
        "https://api.example/.well-known/oauth-protected-resource"
    );
    let app = app(server);

    let metadata = send(
        &app,
        "GET",
        "/.well-known/oauth-protected-resource",
        "",
        "",
        None,
    )
    .await;
    assert_eq!(
        metadata.body,
        "{\"authorization_servers\":[\"https://api.example\"],\"bearer_methods_supported\":[\"header\"],\"resource\":\"https://api.example/mcp\",\"resource_name\":\"BetterGuests\",\"scopes_supported\":[\"stays\"]}\n"
    );

    let registered = send(
        &app,
        "POST",
        "/oauth/register",
        "application/json",
        r#"{"client_name":" App ","redirect_uris":["https://app.example/cb?keep=a b"],"extra":1} trailing"#,
        None,
    )
    .await;
    assert_eq!(registered.status, 201);
    let client: serde_json::Value = serde_json::from_str(&registered.body).unwrap();
    assert_eq!(client["client_name"], "App");
    let client_id = client["client_id"].as_str().unwrap().to_owned();

    let bad_json = send(&app, "POST", "/oauth/register", "", "[1]", None).await;
    assert_eq!(
        bad_json.body,
        "{\"error\":\"invalid_client_metadata\",\"error_description\":\"invalid JSON\"}\n"
    );
    let bad_uri = send(&app, "POST", "/oauth/register", "", "null", None).await;
    assert_eq!(bad_uri.status, 400);
    assert!(bad_uri.body.contains("invalid_redirect_uri"));

    let query = format!(
        "client_id={client_id}&redirect_uri=https%3A%2F%2Fapp.example%2Fcb%3Fkeep%3Da+b&code_challenge={}&code_challenge_method=S256&response_type=code",
        challenge()
    );
    let redirected = send(
        &app,
        "GET",
        &format!("/oauth/authorize?{query}"),
        "",
        "",
        None,
    )
    .await;
    assert_eq!(redirected.status, 302);
    assert_eq!(
        redirected.headers["location"],
        format!("https://web.example/oauth/consent?{query}").as_str()
    );
    let refused = send(&app, "GET", "/oauth/authorize?client_id=nope", "", "", None).await;
    assert_eq!(refused.status, 400);
    assert!(!refused.headers.contains_key("location"));
    assert_eq!(
        refused.body,
        "This sign-in link is not valid. Go back to the app and try connecting again.\n"
    );

    let described = send(&app, "GET", &format!("/describe?{query}"), "", "", None).await;
    assert_eq!(
        described.body,
        "{\"client_name\":\"App\",\"redirect_host\":\"app.example\"}\n"
    );
    assert!(!described.headers.contains_key("cache-control"));

    let answer = serde_json::json!({
        "client_id": client_id,
        "redirect_uri": "https://app.example/cb?keep=a b",
        "code_challenge": challenge(),
        "code_challenge_method": "S256",
        "response_type": "code",
        "state": "x y&z",
        "approve": false,
    });
    let account = Uuid::new_v4();
    let anonymous = send(&app, "POST", "/consent", "", &answer.to_string(), None).await;
    assert_eq!(anonymous.status, 401);
    let denied = send(
        &app,
        "POST",
        "/consent",
        "",
        &answer.to_string(),
        Some(account),
    )
    .await;
    let denied: serde_json::Value = serde_json::from_str(&denied.body).unwrap();
    assert_eq!(
        denied["redirect_url"],
        "https://app.example/cb?error=access_denied&keep=a+b&state=x+y%26z"
    );

    let mut approved = answer.clone();
    approved["approve"] = true.into();
    let approved = send(
        &app,
        "POST",
        "/consent",
        "",
        &approved.to_string(),
        Some(account),
    )
    .await;
    let approved: serde_json::Value = serde_json::from_str(&approved.body).unwrap();
    let target = GoUrl::parse(approved["redirect_url"].as_str().unwrap()).unwrap();
    let code = QueryValues::parse(&target.raw_query).get("code");

    let form = format!(
        "grant_type=authorization_code&client_id={client_id}&code={code}&redirect_uri=https%3A%2F%2Fapp.example%2Fcb%3Fkeep%3Da+b&code_verifier={VERIFIER}"
    );
    let unsupported = send(&app, "POST", "/oauth/token", "text/plain", &form, None).await;
    assert!(unsupported.body.contains("unsupported_grant_type"));
    let malformed = send(
        &app,
        "POST",
        "/oauth/token",
        "application/x-www-form-urlencoded",
        "grant_type=%zz",
        None,
    )
    .await;
    assert!(malformed.body.contains("invalid_request"));
    let issued = send(
        &app,
        "POST",
        "/oauth/token",
        "application/x-www-form-urlencoded; charset=UTF-8",
        &form,
        None,
    )
    .await;
    assert_eq!(issued.status, 200);
    assert_eq!(issued.headers["cache-control"], "no-store");
    let issued: serde_json::Value = serde_json::from_str(&issued.body).unwrap();
    assert_eq!(issued["token_type"], "Bearer");
    assert_eq!(issued["scope"], "stays");
    assert_eq!(issued["expires_in"], 3600);
    let reused = send(
        &app,
        "POST",
        "/oauth/token",
        "application/x-www-form-urlencoded",
        &form,
        None,
    )
    .await;
    assert_eq!(
        reused.body,
        "{\"error\":\"invalid_grant\",\"error_description\":\"the code or token is invalid or expired\"}\n"
    );

    let listed = send(&app, "GET", "/connections", "", "", Some(account)).await;
    assert!(listed.body.contains("\"last_used_at\":null"));
    let gone = send(
        &app,
        "DELETE",
        &format!("/connections/{client_id}"),
        "",
        "",
        Some(account),
    )
    .await;
    assert_eq!(gone.status, 204);
    let empty = send(&app, "GET", "/connections", "", "", Some(account)).await;
    assert_eq!(empty.body, "{\"connections\":[]}\n");
}

struct NoMembers;

#[async_trait]
impl TokenVerifier for NoMembers {
    async fn verify(&self, _: &str) -> Result<ClerkIdentity, BoxError> {
        Err("not a member token".into())
    }
}

#[async_trait]
impl AccountProvisioner for NoMembers {
    async fn ensure_account(&self, _: &Identity) -> Result<Uuid, BoxError> {
        Err("not a member".into())
    }
}

#[tokio::test]
async fn an_agent_token_signs_in_only_on_the_allowed_requests() {
    let (service, client, request) = setup().await;
    let account = Uuid::new_v4();
    let code = service.approve(account, &request).await.unwrap();
    let tokens = service
        .exchange_code(&client.id, &code, &request.redirect_uri, VERIFIER)
        .await
        .unwrap();
    let auth = AuthService::new(Arc::new(NoMembers), Arc::new(NoMembers))
        .with_agent_tokens(service.clone());
    let authenticator = Authenticator::new(Arc::new(auth)).with_agent_allowlist(allowed_for_agent);
    let app = Router::new()
        .fallback(|CurrentUser(id): CurrentUser| async move { id.to_string() })
        .layer(from_fn_with_state(authenticator, require_sign_in));
    let ask = async |method: &str, path: &str, token: &str| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request).await.unwrap().status()
    };

    assert_eq!(
        ask("GET", "/api/v1/bookings", &tokens.access_token).await,
        200
    );
    assert_eq!(
        ask("GET", "/api/v1/messages", &tokens.access_token).await,
        403
    );
    assert_eq!(
        ask("GET", "/api/v1/bookings", &tokens.refresh_token).await,
        401
    );
    assert_eq!(ask("GET", "/api/v1/bookings", "bgat_unknown").await, 401);
}
