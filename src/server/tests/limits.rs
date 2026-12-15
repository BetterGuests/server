use axum::routing::{MethodRouter, any};

use super::*;
use crate::middleware::Budget;
use crate::server::limits::{
    ACCOUNT_WRITES, CHECKOUT_QUOTE, CHECKOUT_QUOTE_PER_LISTING, SEARCH_ASSIST,
    limit_account_writes, limit_checkout_quotes, limit_search_assist, listing_in_path, per_account,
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

async fn quote(route: &MethodRouter, account: Uuid, listing: &str) -> StatusCode {
    let path = format!("/api/v1/listings/{listing}/checkout-quote");
    let mut sent = request("POST", &path, &[("x-real-ip", "203.0.113.30")], "");
    sent.extensions_mut().insert(CurrentUser(account));
    let router = Router::new().fallback_service(route.clone());
    answer(&router, sent).await.status
}

#[tokio::test]
async fn one_place_has_a_checkout_quote_ceiling_shared_by_every_account() {
    let route = limit_checkout_quotes(ok());
    let busy = Uuid::new_v4();
    let accounts_needed = CHECKOUT_QUOTE_PER_LISTING
        .requests
        .div_ceil(CHECKOUT_QUOTE.requests);
    let mut answered = 0;
    for _ in 0..accounts_needed {
        let account = Uuid::new_v4();
        for _ in 0..CHECKOUT_QUOTE.requests {
            if answered < CHECKOUT_QUOTE_PER_LISTING.requests {
                assert_eq!(
                    quote(&route, account, &busy.to_string()).await,
                    StatusCode::OK
                );
                answered += 1;
            }
        }
    }

    let fresh_account = Uuid::new_v4();
    assert_eq!(
        quote(&route, fresh_account, &busy.to_string()).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    let upper_case = busy.to_string().to_uppercase();
    assert_eq!(
        quote(&route, fresh_account, &upper_case).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        quote(&route, fresh_account, &Uuid::new_v4().to_string()).await,
        StatusCode::OK
    );
}

#[test]
fn the_ceiling_key_is_the_place_in_the_path() {
    let listing = Uuid::new_v4();
    for (path, key) in [
        (
            format!("/api/v1/listings/{listing}/checkout-quote"),
            format!("listing:{listing}"),
        ),
        (
            format!("/api/v1/listings/{}/checkout-quote", listing.simple()),
            format!("listing:{listing}"),
        ),
        (
            "/api/v1/listings/not-a-place/checkout-quote".to_owned(),
            "listing:unknown".to_owned(),
        ),
    ] {
        let sent = request("POST", &path, &[], "");
        assert_eq!(listing_in_path(&sent), key, "{path}");
    }
}
