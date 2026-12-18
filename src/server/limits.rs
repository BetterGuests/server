use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::Method;
use axum::middleware::{Next, from_fn_with_state};
use axum::routing::MethodRouter;
use uuid::Uuid;

use crate::middleware::{Budget, Key, RateLimiter, by_client_ip, client_ip, everyone, limit};
use crate::web::CurrentUser;

pub const ACCOUNT_WRITES: Budget = Budget::per_minute(120);
pub const LISTING_CREATE: Budget = Budget::per_day(10);
pub const CALENDAR_SYNC: Budget = Budget::per_hour(30);
pub const INTEREST: Budget = Budget::per_hour(60);
pub const CHANNEX_CONNECT: Budget = Budget::per_hour(30);
pub const CHANNEX_UPDATE: Budget = Budget::per_minute(600);
pub const PMS_SIGN_IN: Budget = Budget::per_hour(20);
pub const PMS_PREVIEW: Budget = Budget::per_hour(20);
pub const PMS_IMPORT: Budget = Budget::per_hour(10);
pub const LISTING_PUBLISH: Budget = Budget::per_day(20);
pub const PHOTO_UPLOAD: Budget = Budget::per_hour(200);
pub const PROOF_UPLOAD: Budget = Budget::per_hour(10);
pub const DESTINATION: Budget = Budget::per_minute(120);
pub const DESTINATION_CEILING: Budget = Budget::per_minute(3000);
pub const BOOKING_REQUEST: Budget = Budget::per_hour(10);
pub const CHECKOUT_QUOTE: Budget = Budget::per_hour(120);
pub const CHECKOUT_QUOTE_PER_LISTING: Budget = Budget::per_hour(600);
pub const CONVERSATION: Budget = Budget::per_hour(20);
pub const MESSAGE: Budget = Budget::per_minute(30);
pub const REVIEW: Budget = Budget::per_hour(20);
pub const STAY_REPORT: Budget = Budget::per_hour(10);
pub const USER_REPORT: Budget = Budget::per_hour(10);
pub const FEEDBACK: Budget = Budget::per_hour(10);
pub const MANUAL_ID: Budget = Budget::per_hour(5);
pub const ID_SESSION: Budget = Budget::per_hour(10);
pub const ID_CLAIM: Budget = Budget::new(10, Duration::from_secs(15 * 60));
pub const ID_UPLOAD: Budget = Budget::per_hour(60);
pub const ID_REVIEW: Budget = Budget::per_hour(600);
pub const WAITLIST_JOIN: Budget = Budget::per_hour(5);
pub const SEARCH_ASSIST: Budget = Budget::per_hour(30);
pub const SEARCH_ASSIST_CEILING: Budget = Budget::per_day(2000);
pub const OAUTH_REGISTER: Budget = Budget::per_hour(20);
pub const OAUTH_TOKEN: Budget = Budget::per_minute(120);
pub const OAUTH_CONSENT: Budget = Budget::per_hour(30);
pub const AGENT_CALL: Budget = Budget::per_minute(300);
pub const WISHLIST_IMPORT: Budget = Budget::per_hour(20);

pub fn account_or_ip(request: &Request) -> String {
    match request
        .extensions()
        .get::<CurrentUser>()
        .filter(|user| !user.0.is_nil())
    {
        Some(user) => format!("account:{}", user.0),
        None => format!("ip:{}", client_ip(request)),
    }
}

fn limited_by(route: MethodRouter, budget: Budget, key: Key) -> MethodRouter {
    route.layer(from_fn_with_state(RateLimiter::new(budget, key), limit))
}

pub fn per_account(budget: Budget, route: MethodRouter) -> MethodRouter {
    limited_by(route, budget, account_or_ip)
}

fn capped(route: MethodRouter, per_client: Budget, ceiling: Budget) -> MethodRouter {
    limited_by(
        limited_by(route, ceiling, everyone),
        per_client,
        by_client_ip,
    )
}

pub fn listing_in_path(request: &Request) -> String {
    let listing = request
        .uri()
        .path()
        .split('/')
        .skip_while(|segment| *segment != "listings")
        .nth(1)
        .and_then(|segment| Uuid::parse_str(segment).ok());
    match listing {
        Some(listing_id) => format!("listing:{listing_id}"),
        None => "listing:unknown".to_owned(),
    }
}

pub fn limit_checkout_quotes(route: MethodRouter) -> MethodRouter {
    per_account(
        CHECKOUT_QUOTE,
        limited_by(route, CHECKOUT_QUOTE_PER_LISTING, listing_in_path),
    )
}

pub fn limit_search_assist(route: MethodRouter) -> MethodRouter {
    capped(route, SEARCH_ASSIST, SEARCH_ASSIST_CEILING)
}

pub fn limit_destination_search(route: MethodRouter) -> MethodRouter {
    capped(route, DESTINATION, DESTINATION_CEILING)
}

async fn writes_only(
    State(limiter): State<Arc<RateLimiter>>,
    request: Request,
    next: Next,
) -> axum::response::Response {
    if matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) {
        return next.run(request).await;
    }
    limit(State(limiter), request, next).await
}

pub fn limit_account_writes(route: MethodRouter) -> MethodRouter {
    route.layer(from_fn_with_state(
        RateLimiter::new(ACCOUNT_WRITES, account_or_ip),
        writes_only,
    ))
}
