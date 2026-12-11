use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use super::loggable_path;

const MAX_TRACKED_CLIENTS: usize = 10_000;
const RAILWAY_CLIENT_IP_HEADER: &str = "x-real-ip";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub requests: u32,
    pub window: Duration,
}

impl Budget {
    pub const DEFAULT_PER_CLIENT: Budget = Budget::per_minute(240);

    pub const fn new(requests: u32, window: Duration) -> Self {
        Self { requests, window }
    }

    pub const fn per_minute(requests: u32) -> Self {
        Self::new(requests, Duration::from_secs(60))
    }

    pub const fn per_hour(requests: u32) -> Self {
        Self::new(requests, Duration::from_secs(60 * 60))
    }

    pub const fn per_day(requests: u32) -> Self {
        Self::new(requests, Duration::from_secs(24 * 60 * 60))
    }
}

pub type Key = fn(&Request) -> String;

struct Window {
    count: u32,
    ends: Instant,
}

pub struct RateLimiter {
    budget: Budget,
    key: Key,
    clients: Mutex<HashMap<String, Window>>,
}

impl RateLimiter {
    pub fn new(budget: Budget, key: Key) -> Arc<Self> {
        Arc::new(Self {
            budget,
            key,
            clients: Mutex::new(HashMap::new()),
        })
    }

    pub fn allow_at(&self, key: &str, now: Instant) -> bool {
        let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        if clients.len() >= MAX_TRACKED_CLIENTS {
            clients.retain(|_, window| now <= window.ends);
        }
        match clients.get_mut(key) {
            Some(window) if now <= window.ends => {
                if window.count >= self.budget.requests {
                    return false;
                }
                window.count += 1;
                true
            }
            _ => {
                let ends = now + self.budget.window;
                clients.insert(key.to_owned(), Window { count: 1, ends });
                true
            }
        }
    }
}

pub async fn limit(
    State(limiter): State<Arc<RateLimiter>>,
    request: Request,
    next: Next,
) -> Response {
    let key = (limiter.key)(&request);
    if limiter.allow_at(&key, Instant::now()) {
        return next.run(request).await;
    }
    tracing::warn!(
        method = %request.method(),
        path = loggable_path(request.uri().path()),
        limit = limiter.budget.requests,
        window = written_like_before(limiter.budget.window),
        "Rate limit hit"
    );
    (
        StatusCode::TOO_MANY_REQUESTS,
        [
            (
                header::RETRY_AFTER,
                limiter.budget.window.as_secs().to_string(),
            ),
            (header::CONTENT_TYPE, "application/json".to_owned()),
        ],
        r#"{"error":"too many requests, try again later"}"#,
    )
        .into_response()
}

fn written_like_before(window: Duration) -> String {
    let seconds = window.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match (hours, minutes) {
        (0, 0) => format!("{seconds}s"),
        (0, _) => format!("{minutes}m{seconds}s"),
        _ => format!("{hours}h{minutes}m{seconds}s"),
    }
}

pub fn client_ip(request: &Request) -> String {
    let proxied = request
        .headers()
        .get(RAILWAY_CLIENT_IP_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<IpAddr>().ok());
    proxied
        .or_else(|| {
            request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|info| info.0.ip())
        })
        .map(bucket)
        .unwrap_or_default()
}

/// One bucket per IPv4 address and per IPv6 /64, the block one home or server usually gets.
fn bucket(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let [a, b, c, d, ..] = v6.segments();
                format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
            }
        },
    }
}

pub fn by_client_ip(request: &Request) -> String {
    client_ip(request)
}

pub fn everyone(_: &Request) -> String {
    "everyone".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::middleware::from_fn_with_state;
    use axum::routing::get;
    use tower::ServiceExt;

    fn limited(requests: u32, key: Key) -> Router {
        let limiter = RateLimiter::new(Budget::per_minute(requests), key);
        Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(from_fn_with_state(limiter, limit))
    }

    async fn send(app: &Router, headers: &[(&str, &str)]) -> Response {
        let mut request = Request::builder().uri("/");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        app.clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    fn by_account(request: &Request) -> String {
        request
            .headers()
            .get("x-account")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    }

    #[tokio::test]
    async fn a_spoofed_forwarded_for_cannot_dodge_the_limit_and_the_refusal_says_when_to_retry() {
        let app = limited(2, by_client_ip);
        let mut answers = Vec::new();
        for spoofed in ["198.51.100.0", "198.51.100.1", "198.51.100.2"] {
            let headers = [("x-real-ip", "203.0.113.5"), ("x-forwarded-for", spoofed)];
            answers.push(send(&app, &headers).await);
        }
        let statuses: Vec<u16> = answers
            .iter()
            .map(|answer| answer.status().as_u16())
            .collect();
        assert_eq!(statuses, [200, 200, 429]);
        assert_eq!(answers[2].headers()[header::RETRY_AFTER], "60");
    }

    #[tokio::test]
    async fn a_real_ip_that_is_not_an_address_cannot_mint_new_buckets() {
        let app = limited(2, by_client_ip);
        let mut statuses = Vec::new();
        for junk in ["a", "b", "c"] {
            statuses.push(send(&app, &[("x-real-ip", junk)]).await.status().as_u16());
        }
        assert_eq!(statuses, [200, 200, 429]);
    }

    #[tokio::test]
    async fn addresses_in_one_ipv6_64_share_a_bucket() {
        let app = limited(2, by_client_ip);
        let mut statuses = Vec::new();
        for address in ["2001:db8:1:2::1", "2001:db8:1:2::2", "2001:db8:1:2:ffff::9"] {
            statuses.push(
                send(&app, &[("x-real-ip", address)])
                    .await
                    .status()
                    .as_u16(),
            );
        }
        assert_eq!(statuses, [200, 200, 429]);
        let other = send(&app, &[("x-real-ip", "2001:db8:1:3::1")]).await;
        assert_eq!(other.status().as_u16(), 200);
    }

    #[tokio::test]
    async fn the_middleware_keeps_a_separate_bucket_per_key() {
        let app = limited(1, by_account);
        for (account, status) in [("a", 200), ("b", 200), ("a", 429)] {
            let answer = send(&app, &[("x-account", account)]).await;
            assert_eq!(answer.status().as_u16(), status);
        }
    }

    #[test]
    fn each_key_has_its_own_budget_that_resets_after_the_window() {
        let limiter = RateLimiter::new(Budget::per_minute(2), by_client_ip);
        let start = Instant::now();
        assert!(limiter.allow_at("a", start));
        assert!(limiter.allow_at("a", start));
        assert!(!limiter.allow_at("a", start));
        assert!(limiter.allow_at("b", start));
        assert!(limiter.allow_at("a", start + Duration::from_secs(61)));
    }

    #[test]
    fn windows_are_logged_as_durations_were_before() {
        for (window, written) in [(60, "1m0s"), (900, "15m0s"), (86_400, "24h0m0s")] {
            assert_eq!(written_like_before(Duration::from_secs(window)), written);
        }
    }

    #[test]
    fn only_the_platform_header_names_the_client() {
        let mut request = Request::builder()
            .header("x-forwarded-for", "9.9.9.9")
            .body(Body::empty())
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 1], 4000))));
        assert_eq!(client_ip(&request), "10.0.0.1");
        request
            .headers_mut()
            .insert("x-real-ip", " 1.2.3.4 ".parse().unwrap());
        assert_eq!(client_ip(&request), "1.2.3.4");
    }
}
