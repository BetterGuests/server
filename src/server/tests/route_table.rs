use std::collections::BTreeSet;
use std::time::Duration;

use sqlx::postgres::PgPoolOptions;

use super::*;
use crate::server::routes::tables;
use crate::server::{RouteJobs, route_deps, routes};

const PUBLIC: [&str; 33] = [
    "/mcp",
    "GET /.well-known/oauth-authorization-server",
    "GET /.well-known/oauth-protected-resource",
    "GET /.well-known/oauth-protected-resource/mcp",
    "GET /api/v1/calendars/{file}",
    "GET /api/v1/destinations/resolve",
    "GET /api/v1/destinations/suggest",
    "GET /api/v1/email/unsubscribe",
    "GET /api/v1/features",
    "GET /api/v1/listings",
    "GET /api/v1/listings/featured",
    "GET /api/v1/listings/search",
    "GET /api/v1/listings/{listing_id}",
    "GET /api/v1/listings/{listing_id}/booked-dates",
    "GET /api/v1/listings/{listing_id}/cover",
    "GET /api/v1/listings/{listing_id}/nearby",
    "GET /api/v1/listings/{listing_id}/quote",
    "GET /api/v1/listings/{listing_id}/reviews",
    "GET /api/v1/listings/{listing_id}/reviews/summary",
    "GET /api/v1/listings/{listing_id}/stay-rules",
    "GET /api/v1/oauth/authorization",
    "GET /api/v1/realtime",
    "GET /api/v1/reviews",
    "GET /api/v1/users/{user_id}",
    "GET /health",
    "GET /oauth/authorize",
    "GET /ready",
    "POST /api/v1/email/unsubscribe",
    "POST /api/v1/search/interpret",
    "POST /api/v1/waitlist",
    "POST /oauth/register",
    "POST /oauth/token",
    "POST /webhooks/stripe",
];

const OUTER_BUT_SIGNED_IN: [&str; 2] = ["/api/v1/", "DELETE /api/v1/verification/data"];

const SIGNED_IN: &str = include_str!("signed_in_routes.txt");

fn setting(name: &str) -> String {
    match name {
        "ALLOWED_ORIGINS" => r#"["http://localhost:3000"]"#,
        "CLERK_SECRET_KEY" => "sk_test_route_table",
        "API_PUBLIC_URL" => "http://localhost:8080",
        "APP_WEB_URL" => "http://localhost:3000",
        "AGENT_CONFIRM_SECRET" => "route-table-agent-confirm-secret-0123456789",
        "GUEST_VERIFICATION" => "progressive",
        "TRUST_HASH_KEY" => "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
        "IDENTITY_SERVICE_URL" => "http://127.0.0.1:1",
        "IDENTITY_SERVICE_SECRET" => "route-table-identity-secret-0123456789",
        "GEOAPIFY_API_KEY" => "route-table",
        "SMART_SEARCH_ENABLED" => "true",
        "ANTHROPIC_API_KEY" => "route-table",
        "STRIPE_SECRET_KEY" => "sk_test_route_table",
        "TEST_TIME_SKIP" => "true",
        "TEST_SKIP_ACCOUNTS" => "all",
        "HOSPITABLE_CLIENT_ID" => "route-table-hospitable",
        "HOSPITABLE_CLIENT_SECRET" => "route-table-hospitable-secret",
        "PMS_TOKEN_KEY" => "route-table-personal-token-key-0123456789",
        _ => "",
    }
    .to_owned()
}

fn wired_with_jobs(lookup: &dyn Fn(&str) -> String) -> (RouteDeps, RouteJobs) {
    let pool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(100))
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .expect("lazy pool");
    route_deps(&pool, lookup).expect("every feature wires")
}

fn wired(lookup: &dyn Fn(&str) -> String) -> RouteDeps {
    wired_with_jobs(lookup).0
}

fn everything_on() -> RouteDeps {
    wired(&setting)
}

#[tokio::test]
async fn checkout_quotes_are_mounted_only_when_hospitable_sign_in_is_set_up() {
    let without_hospitable = wired(&|name: &str| {
        if name.starts_with("HOSPITABLE_") || name == "PMS_TOKEN_KEY" {
            String::new()
        } else {
            setting(name)
        }
    });
    let api = tables(&without_hospitable)
        .signed_in
        .expect("the signed-in routes are mounted");
    let mounted = owned(&api.patterns());
    assert!(!mounted.contains("POST /api/v1/listings/{listing_id}/checkout-quote"));
    assert!(mounted.contains("POST /api/v1/bookings"));
}

#[tokio::test]
async fn repull_is_wired_only_when_switched_on_and_its_route_needs_the_secret_too() {
    let with_repull = |enabled: &'static str, secret: &'static str| {
        wired_with_jobs(&move |name: &str| match name {
            "REPULL_ENABLED" => enabled.to_owned(),
            "REPULL_API_KEY" => "sk_test_route_table".to_owned(),
            "REPULL_WEBHOOK_SECRET" => secret.to_owned(),
            _ => setting(name),
        })
    };
    let (off, jobs_when_off) = with_repull("", "route-table-repull-secret");
    let (on, jobs_when_on) = with_repull("true", "");
    let (listening, _) = with_repull("true", "route-table-repull-secret");
    assert!(off.repull.is_none());
    assert!(jobs_when_off.repull_sync.is_none());
    assert!(jobs_when_off.repull_sends.is_none());
    assert!(on.repull.is_some());
    assert!(jobs_when_on.repull_sync.is_some());
    assert!(jobs_when_on.repull_sends.is_some());
    let mounted = |deps: &RouteDeps| {
        let tables = tables(deps);
        let signed_in = tables
            .signed_in
            .expect("the signed-in routes are mounted")
            .patterns()
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        (owned(&tables.public.patterns()), signed_in)
    };
    let (public_when_off, signed_in_when_off) = mounted(&off);
    let (public_when_on, signed_in_when_on) = mounted(&on);
    assert_eq!(public_when_on, public_when_off);
    assert_eq!(
        signed_in_when_on
            .difference(&signed_in_when_off)
            .collect::<Vec<_>>(),
        [
            "GET /api/v1/hosting/pms/repull/providers",
            "POST /api/v1/hosting/pms/repull/finish",
            "POST /api/v1/hosting/pms/repull/start",
        ]
    );
    assert!(signed_in_when_off.is_subset(&signed_in_when_on));
    let (public_when_listening, signed_in_when_listening) = mounted(&listening);
    assert_eq!(signed_in_when_listening, signed_in_when_on);
    assert_eq!(
        public_when_listening
            .difference(&public_when_off)
            .collect::<Vec<_>>(),
        ["POST /webhooks/repull"]
    );
    let refused = unauthenticated(&routes(&on), "POST /api/v1/hosting/pms/repull/start", 0).await;
    assert_eq!(
        (refused.status, refused.body.as_str()),
        (StatusCode::UNAUTHORIZED, SIGN_IN_FIRST)
    );
}

fn signed_in_patterns() -> BTreeSet<String> {
    SIGNED_IN.lines().map(str::to_owned).collect()
}

fn owned(patterns: &[&str]) -> BTreeSet<String> {
    patterns
        .iter()
        .map(|pattern| (*pattern).to_owned())
        .collect()
}

#[tokio::test]
async fn only_listed_routes_are_public_and_every_route_is_listed() {
    let tables = tables(&everything_on());
    let outer = owned(&tables.public.patterns());
    let mut expected = owned(&PUBLIC);
    expected.extend(owned(&OUTER_BUT_SIGNED_IN));
    assert_eq!(outer, expected);
    let api = tables.signed_in.expect("the signed-in routes are mounted");
    assert_eq!(owned(&api.patterns()), signed_in_patterns());
}

fn concrete(pattern: &str) -> (&str, String) {
    let (method, path) = pattern.split_once(' ').unwrap_or(("POST", pattern));
    let filled: Vec<&str> = path
        .split('/')
        .map(|segment| {
            if segment.starts_with('{') {
                "7d9f3a52-0000-4000-8000-000000000000"
            } else {
                segment
            }
        })
        .collect();
    (method, filled.join("/"))
}

async fn unauthenticated(router: &Router, pattern: &str, client: usize) -> Answer {
    let (method, path) = concrete(pattern);
    let client = format!("198.51.100.{}", client % 250);
    answer(
        router,
        request(method, &path, &[("x-real-ip", &client)], ""),
    )
    .await
}

const SIGN_IN_FIRST: &str = "{\"error\":\"authentication required\"}\n";

#[tokio::test]
async fn every_signed_in_route_turns_away_strangers() {
    let router = routes(&everything_on());
    let patterns = signed_in_patterns();
    assert!(patterns.len() > 100, "only {} routes", patterns.len());
    let all = patterns.iter().map(String::as_str).chain([
        "DELETE /api/v1/verification/data",
        "GET /api/v1/no-such-thing",
    ]);
    for (client, pattern) in all.enumerate() {
        let refused = unauthenticated(&router, pattern, client).await;
        assert_eq!(
            (refused.status, refused.body.as_str()),
            (StatusCode::UNAUTHORIZED, SIGN_IN_FIRST),
            "{pattern} is shadowed by a public route"
        );
    }
}

#[tokio::test]
async fn no_public_route_asks_for_a_sign_in() {
    let router = routes(&everything_on());
    for (client, pattern) in PUBLIC.iter().enumerate() {
        let answered = unauthenticated(&router, pattern, client).await;
        assert_ne!(answered.body, SIGN_IN_FIRST, "{pattern} needs a sign-in");
        assert_ne!(
            answered.status,
            StatusCode::METHOD_NOT_ALLOWED,
            "{pattern} is not mounted"
        );
    }
}
