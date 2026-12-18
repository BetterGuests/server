use std::sync::atomic::{AtomicUsize, Ordering};

use axum::routing::any;

use super::*;
use crate::logging::captured::Captured;
use crate::middleware::Budget;
use crate::nearby;
use crate::server::adapters::ListingLocations;
use crate::server::routes;
use crate::server::stack::with_middleware;
use crate::server::wiring::{allowed_origins, id_checks_enabled, progressive_verification};
use crate::{listings, verification};

#[tokio::test]
async fn health_is_independent_of_the_database() {
    let mut deps = bare();
    deps.database = Arc::new(Database(false));
    let healthy = answer(&routes(&deps), request("GET", "/health", &[], "")).await;
    assert_eq!(healthy.status, StatusCode::OK);
    assert_eq!(healthy.body, "OK");
    assert_eq!(
        healthy.headers[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
}

#[tokio::test]
async fn readiness_checks_the_database() {
    for (up, wanted, body) in [
        (true, StatusCode::OK, "READY"),
        (false, StatusCode::SERVICE_UNAVAILABLE, "NOT READY\n"),
    ] {
        let mut deps = bare();
        deps.database = Arc::new(Database(up));
        let ready = answer(&routes(&deps), request("GET", "/ready", &[], "")).await;
        assert_eq!((ready.status, ready.body.as_str()), (wanted, body));
    }
}

#[derive(Default)]
struct Deleter(AtomicUsize);

#[async_trait]
impl verification::IdDeleter for Deleter {
    async fn delete_id_data(
        &self,
        _: Uuid,
    ) -> Result<verification::DeletionResult, verification::Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(verification::DeletionResult::default())
    }
}

fn with_deleter(authenticate: Wrapper) -> (Router, Arc<Deleter>) {
    let deleter = Arc::new(Deleter::default());
    let mut deps = bare();
    deps.verification = Some(Arc::new(verification::VerificationHttp::new(
        None,
        Some(deleter.clone()),
    )));
    deps.authenticate = Some(authenticate);
    (routes(&deps), deleter)
}

#[tokio::test]
async fn vendor_id_check_routes_are_gone() {
    let (router, _) = with_deleter(reject_all());
    for path in [
        "/api/v1/webhooks/persona",
        "/api/v1/webhooks/stripe-identity",
        "/api/v1/verification/inquiries",
    ] {
        let refused = status(&router, "POST", path).await;
        assert!(
            refused == StatusCode::UNAUTHORIZED || refused == StatusCode::NOT_FOUND,
            "{path}: {refused}"
        );
    }
}

#[tokio::test]
async fn deleting_id_data_needs_a_sign_in_and_only_delete_reaches_it() {
    let (router, deleter) = with_deleter(reject_all());
    assert_eq!(
        status(&router, "DELETE", "/api/v1/verification/data").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(deleter.0.load(Ordering::SeqCst), 0);

    let (router, deleter) = with_deleter(let_through());
    for method in ["GET", "POST", "PUT", "PATCH"] {
        let other = status(&router, method, "/api/v1/verification/data").await;
        assert_ne!(other, StatusCode::OK, "{method}");
    }
    assert_eq!(deleter.0.load(Ordering::SeqCst), 0);
}

struct Places;

#[async_trait]
impl nearby::PlaceSearcher for Places {
    async fn search(&self, _: Uuid, _: &str) -> Result<Vec<nearby::Place>, nearby::Error> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn nearby_places_are_public_and_absent_without_a_handler() {
    let path = format!("/api/v1/listings/{}/nearby?category=drinks", Uuid::new_v4());
    let mut deps = bare();
    assert_eq!(
        status(&routes(&deps), "GET", &path).await,
        StatusCode::NOT_FOUND
    );
    deps.nearby = Some(Arc::new(Places));
    assert_eq!(status(&routes(&deps), "GET", &path).await, StatusCode::OK);
}

struct Published(Option<listings::PublicListing>);

#[async_trait]
impl listings::PublishedListingReader for Published {
    async fn list_published(&self) -> Result<Vec<listings::PublicListing>, listings::Error> {
        Ok(Vec::new())
    }

    async fn get_published(&self, _: Uuid) -> Result<listings::PublicListing, listings::Error> {
        self.0.clone().ok_or(listings::Error::ListingNotFound)
    }
}

#[tokio::test]
async fn listing_locations_map_not_found_and_keep_public_coordinates() {
    use nearby::LocationReader;

    let missing = ListingLocations(Arc::new(Published(None)));
    assert!(matches!(
        missing.location(Uuid::new_v4()).await,
        Err(nearby::Error::ListingNotFound)
    ));

    let mut listing = listings::PublicListing::default();
    listing.location.latitude = 20.71;
    listing.location.longitude = -156.45;
    let present = ListingLocations(Arc::new(Published(Some(listing))));
    let point = present.location(Uuid::new_v4()).await.expect("a point");
    assert_eq!((point.latitude, point.longitude), (20.71, -156.45));
}

fn behind_middleware(origin: &str) -> Router {
    with_middleware(
        Router::new().fallback_service(any(|| async { StatusCode::OK })),
        &[origin.to_owned()],
    )
}

const ORIGIN: &str = "https://app.example.test";

#[tokio::test]
async fn rate_limited_responses_still_carry_cors_headers() {
    let router = behind_middleware(ORIGIN);
    let headers = [("origin", ORIGIN), ("x-real-ip", "203.0.113.9")];
    let allowed = Budget::DEFAULT_PER_CLIENT;
    let mut last = None;
    for _ in 0..=allowed.requests {
        let sent = request("GET", "/api/v1/listings", &headers, "");
        last = Some(answer(&router, sent).await);
    }
    let last = last.expect("requests were sent");
    assert_eq!(last.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(last.headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], ORIGIN);
    assert_eq!(
        last.body,
        r#"{"error":"too many requests, try again later"}"#
    );
}

#[tokio::test]
async fn channex_updates_do_not_share_the_general_rate_limit() {
    let router = behind_middleware(ORIGIN);
    for _ in 0..=Budget::DEFAULT_PER_CLIENT.requests {
        let headers = [("x-real-ip", "203.0.113.11")];
        let sent = request("POST", "/api/v1/channex/changes/", &headers, "");
        assert_eq!(answer(&router, sent).await.status, StatusCode::OK);
    }
}

#[tokio::test]
async fn preflights_are_cached_and_do_not_spend_the_rate_limit() {
    let router = behind_middleware(ORIGIN);
    let preflight = [
        ("origin", ORIGIN),
        ("access-control-request-method", "GET"),
        ("access-control-request-headers", "authorization"),
        ("x-real-ip", "203.0.113.10"),
    ];
    for _ in 0..500 {
        let sent = request("OPTIONS", "/api/v1/conversations", &preflight, "");
        let allowed = answer(&router, sent).await;
        assert_eq!(allowed.status, StatusCode::OK);
        assert_eq!(allowed.headers[header::ACCESS_CONTROL_MAX_AGE], "600");
    }
    let real = [("origin", ORIGIN), ("x-real-ip", "203.0.113.10")];
    let sent = request("GET", "/api/v1/conversations", &real, "");
    assert_eq!(answer(&router, sent).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_panicking_handler_answers_with_a_json_error_and_security_headers() {
    let mut deps = bare();
    deps.authenticate = Some(let_through());
    let broken = answer(
        &routes(&deps),
        request("GET", "/api/v1/compliance/status", &[], ""),
    )
    .await;
    assert_eq!(broken.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(broken.body, r#"{"error":"internal server error"}"#);
    assert!(broken.headers.contains_key(header::X_CONTENT_TYPE_OPTIONS));
}

#[test]
fn the_guest_verification_switch_refuses_typos() {
    for (value, wanted) in [
        ("", false),
        ("id_always", false),
        (" Progressive ", true),
        ("progressive", true),
    ] {
        assert_eq!(
            progressive_verification(&|_| value.to_owned()),
            Ok(wanted),
            "{value:?}"
        );
    }
    for bad in ["on", "true", "progresive", "off"] {
        assert!(
            progressive_verification(&|_| bad.to_owned()).is_err(),
            "{bad} accepted"
        );
    }
}

#[test]
fn none_mode_turns_id_checks_off_and_is_not_progressive() {
    assert_eq!(id_checks_enabled(&|_| "none".to_owned()), Ok(false));
    assert_eq!(progressive_verification(&|_| "none".to_owned()), Ok(false));
    for on in ["", "id_always", "progressive"] {
        assert_eq!(id_checks_enabled(&|_| on.to_owned()), Ok(true), "{on:?}");
    }
    assert!(id_checks_enabled(&|_| "off".to_owned()).is_err());
}

#[test]
fn allowed_origins_are_a_json_list() {
    assert_eq!(
        allowed_origins(r#"["http://localhost:3000"]"#),
        Ok(vec!["http://localhost:3000".to_owned()])
    );
    assert_eq!(allowed_origins("null"), Ok(Vec::new()));
    assert_eq!(
        allowed_origins(""),
        Err("unexpected end of JSON input".to_owned())
    );
    assert!(allowed_origins("http://localhost:3000").is_err());
}

#[tokio::test]
async fn a_calendar_link_secret_never_reaches_the_logs() {
    let router = with_middleware(
        Router::new()
            .route(
                "/api/v1/calendars/{file}",
                any(|| async {
                    if true {
                        panic!("export failed");
                    }
                }),
            )
            .fallback(|| async { StatusCode::NOT_FOUND }),
        &[],
    );
    let captured = Captured::default();
    let guard = captured.install();

    for path in [
        "/api/v1/calendars/top-secret.ics",
        "/api/v1/%63alendars/top-secret.ics",
        "//api/v1//calendars/top-secret.ics",
    ] {
        for _ in 0..90 {
            answer(&router, request("GET", path, &[], "")).await;
        }
    }
    drop(guard);

    let mut lines = captured.lines("Panic recovered");
    assert!(!lines.is_empty());
    let limited = captured.lines("Rate limit hit");
    assert!(!limited.is_empty());
    lines.extend(limited);
    for line in lines {
        assert!(!line.to_string().contains("top-secret"), "{line}");
    }
}
