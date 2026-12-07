use axum::routing::{MethodRouter, any};

use super::*;
use crate::middleware::Budget;
use crate::server::limits::{
    ACCOUNT_WRITES, SEARCH_ASSIST, limit_account_writes, limit_search_assist, per_account,
};

fn ok() -> MethodRouter {
    any(|| async { StatusCode::OK })
}

async fn send(
    route: &MethodRouter,
    method: &str,
    account: Option<Uuid>,
    client: &str,
) -> StatusCode {
    let mut sent = request(method, "/api/v1/listings", &[("x-real-ip", client)], "");
    if let Some(account) = account {
        sent.extensions_mut().insert(CurrentUser(account));
    }
    let router = Router::new().fallback_service(route.clone());
    answer(&router, sent).await.status
}

#[tokio::test]
async fn an_account_limit_follows_the_account_across_addresses() {
    let route = per_account(Budget::per_day(2), ok());
    let bot = Some(Uuid::new_v4());
    send(&route, "POST", bot, "203.0.113.1").await;
    send(&route, "POST", bot, "203.0.113.2").await;
    assert_eq!(
        send(&route, "POST", bot, "203.0.113.3").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    let other = Some(Uuid::new_v4());
    assert_eq!(
        send(&route, "POST", other, "203.0.113.3").await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn signed_out_requests_are_limited_by_address() {
    let route = per_account(Budget::per_day(1), ok());
    send(&route, "POST", None, "203.0.113.9").await;
    assert_eq!(
        send(&route, "POST", None, "203.0.113.9").await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn the_account_write_limit_leaves_reads_alone() {
    let route = limit_account_writes(ok());
    let account = Some(Uuid::new_v4());
    for _ in 0..ACCOUNT_WRITES.requests {
        send(&route, "POST", account, "203.0.113.4").await;
    }
    assert_eq!(
        send(&route, "POST", account, "203.0.113.4").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        send(&route, "GET", account, "203.0.113.4").await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn smart_search_is_limited_per_address_because_every_call_costs_money() {
    let route = limit_search_assist(ok());
    for _ in 0..SEARCH_ASSIST.requests {
        send(&route, "POST", None, "203.0.113.20").await;
    }
    assert_eq!(
        send(&route, "POST", None, "203.0.113.20").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        send(&route, "POST", None, "203.0.113.21").await,
        StatusCode::OK
    );
}
