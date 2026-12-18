use std::collections::BTreeSet;
use std::time::Duration;

use sqlx::postgres::PgPoolOptions;

use super::*;
use crate::server::routes::tables;
use crate::server::{route_deps, routes};

const PUBLIC: [&str; 34] = [
    "/mcp",
    "GET /.well-known/oauth-authorization-server",
    "GET /.well-known/oauth-protected-resource",
    "GET /.well-known/oauth-protected-resource/mcp",
    "GET /api/v1/calendars/{file}",
    "GET /api/v1/channex/mapping_details/",
    "GET /api/v1/channex/test_connection/",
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
    "GET /api/v1/oauth/authorization",
    "GET /api/v1/realtime",
    "GET /api/v1/reviews",
    "GET /api/v1/users/{user_id}",
    "GET /health",
    "GET /oauth/authorize",
    "GET /ready",
    "POST /api/v1/channex/changes/",
    "POST /api/v1/email/unsubscribe",
    "POST /api/v1/search/interpret",
    "POST /api/v1/waitlist",
    "POST /oauth/register",
    "POST /oauth/token",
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
        "CHANNEX_API_KEY" => "route-table-channex-key-0123456789abcdef",
        "HOSPITABLE_CLIENT_ID" => "route-table-hospitable",
        "HOSPITABLE_CLIENT_SECRET" => "route-table-hospitable-secret",
        _ => "",
    }
    .to_owned()
}

fn wired(lookup: &dyn Fn(&str) -> String) -> RouteDeps {
    let pool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(100))
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .expect("lazy pool");
    let (deps, _) = route_deps(&pool, lookup).expect("every feature wires");
    deps
}

fn everything_on() -> RouteDeps {
    wired(&setting)
}

#[tokio::test]
async fn checkout_quotes_are_mounted_only_when_hospitable_sign_in_is_set_up() {
    let without_hospitable = wired(&|name: &str| {
        if name.starts_with("HOSPITABLE_") {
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
async fn channex_is_off_until_its_key_is_set() {
    let without_key = wired(&|name: &str| match name {
        "CHANNEX_API_KEY" => String::new(),
        _ => setting(name),
    });
    let tables = tables(&without_key);
    let signed_in = tables.signed_in.expect("the signed-in routes are mounted");
    let mounted = owned(&tables.public.patterns())
        .into_iter()
        .chain(owned(&signed_in.patterns()));
    assert_eq!(mounted.filter(|route| route.contains("channex")).count(), 0);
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
