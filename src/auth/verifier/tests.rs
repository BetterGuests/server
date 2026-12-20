use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use jsonwebtoken::{EncodingKey, Header};
use serde_json::json;

use super::*;

const SECRET_B64: &str = "c2VjcmV0LXNlY3JldC1zZWNyZXQtc2VjcmV0LXNlY3JldA";
const SECRET: &[u8] = b"secret-secret-secret-secret-secret";

fn key(id: &str) -> Jwk {
    serde_json::from_value(json!({"kty": "oct", "alg": "HS256", "kid": id, "k": SECRET_B64}))
        .unwrap()
}

#[derive(Default)]
struct Source {
    keys: StdMutex<Vec<&'static str>>,
    down: StdMutex<bool>,
    fetches: AtomicUsize,
}

#[async_trait]
impl KeySource for Source {
    async fn fetch(&self) -> Result<JwkSet, String> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        if *self.down.lock().unwrap() {
            return Err("clerk down".into());
        }
        Ok(JwkSet {
            keys: self.keys.lock().unwrap().iter().map(|id| key(id)).collect(),
        })
    }
}

fn cache(source: &Arc<Source>) -> KeyCache {
    KeyCache {
        source: source.clone(),
        cached: Mutex::default(),
    }
}

fn seconds(count: u64) -> Duration {
    Duration::from_secs(count)
}

#[tokio::test]
async fn keys_are_fetched_once_and_unknown_ids_cannot_force_more() {
    let source = Arc::new(Source::default());
    source.keys.lock().unwrap().push("a");
    let cache = cache(&source);
    let start = Instant::now();
    for _ in 0..3 {
        cache.key("a", start).await.unwrap();
        assert!(cache.key("nope", start).await.is_err());
    }
    assert_eq!(source.fetches.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_rotated_key_is_found_and_a_removed_key_stops_working() {
    let source = Arc::new(Source::default());
    source.keys.lock().unwrap().push("old");
    let cache = cache(&source);
    let start = Instant::now();
    cache.key("old", start).await.unwrap();
    *source.keys.lock().unwrap() = vec!["new"];
    cache.key("new", start + seconds(11)).await.unwrap();
    assert!(cache.key("old", start + seconds(22)).await.is_err());
}

#[tokio::test]
async fn an_outage_keeps_known_keys_working_for_one_day() {
    let source = Arc::new(Source::default());
    source.keys.lock().unwrap().push("a");
    let cache = cache(&source);
    let start = Instant::now();
    cache.key("a", start).await.unwrap();
    *source.down.lock().unwrap() = true;
    cache.key("a", start + seconds(23 * 3600)).await.unwrap();
    assert!(cache.key("a", start + seconds(25 * 3600)).await.is_err());
}

fn token(issuer: &str, subject: &str, user_id: &str, expires_in: i64) -> String {
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some("a".into());
    let claims = json!({
        "iss": issuer,
        "sub": subject,
        "userId": user_id,
        "exp": chrono::Utc::now().timestamp() + expires_in,
    });
    jsonwebtoken::encode(&header, &claims, &EncodingKey::from_secret(SECRET).unwrap()).unwrap()
}

#[test]
fn only_a_different_user_id_claim_counts_as_the_first_clerk_id() {
    let same = verify_with(
        &token("https://clerk.example.com", "user_a", "user_a", 60),
        &key("a"),
    )
    .unwrap();
    assert_eq!(same.original_user_id, "");
    let moved = verify_with(
        &token("https://x.clerk.accounts.dev", "user_b", "user_a", 60),
        &key("a"),
    )
    .unwrap();
    assert_eq!(
        (moved.user_id.as_str(), moved.original_user_id.as_str()),
        ("user_b", "user_a")
    );
}

#[test]
fn expired_tokens_and_foreign_issuers_are_refused() {
    assert!(
        verify_with(
            &token("https://clerk.example.com", "user_a", "", -60),
            &key("a")
        )
        .is_err()
    );
    assert!(
        verify_with(
            &token("https://evil.example.com", "user_a", "", 60),
            &key("a")
        )
        .is_err()
    );
}

#[test]
fn a_token_without_an_expiry_is_refused() {
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some("a".into());
    let claims = json!({"iss": "https://clerk.example.com", "sub": "user_a", "userId": ""});
    let token =
        jsonwebtoken::encode(&header, &claims, &EncodingKey::from_secret(SECRET).unwrap()).unwrap();
    assert!(verify_with(&token, &key("a")).is_err());
}

#[test]
fn the_secret_key_is_required() {
    assert!(ClerkConfig::from_lookup(|_| "  ".into()).is_err());
}
