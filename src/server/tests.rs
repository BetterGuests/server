use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{Next, from_fn};
use axum::response::IntoResponse;
use axum::routing::MethodRouter;
use tower::ServiceExt;
use uuid::Uuid;

use super::status::Pinger;
use super::{RouteDeps, Wrapper};
use crate::auth::BoxError;
use crate::web::CurrentUser;

mod behavior;
mod boundaries;
mod features;
mod limits;
mod route_table;
mod signed_in_features;
mod supervision;

struct Database(bool);

#[async_trait]
impl Pinger for Database {
    async fn ping(&self) -> Result<(), BoxError> {
        if self.0 {
            Ok(())
        } else {
            Err("database unavailable".into())
        }
    }
}

fn bare() -> RouteDeps {
    let mut deps = RouteDeps::new(Arc::new(Database(true)));
    deps.origins = vec!["http://localhost:3000".to_owned()];
    deps
}

fn reject_all() -> Wrapper {
    Arc::new(|route: MethodRouter| {
        route.layer(from_fn(|_: Request, _: Next| async {
            StatusCode::UNAUTHORIZED.into_response()
        }))
    })
}

fn let_through() -> Wrapper {
    Arc::new(|route: MethodRouter| route)
}

fn sign_in_as(account: Uuid) -> Wrapper {
    Arc::new(move |route: MethodRouter| {
        route.layer(from_fn(
            move |mut request: Request, next: Next| async move {
                if !request.headers().contains_key(header::AUTHORIZATION) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                request.extensions_mut().insert(CurrentUser(account));
                next.run(request).await
            },
        ))
    })
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

async fn answer(router: &Router, request: Request) -> Answer {
    let response = router.clone().oneshot(request).await.expect("infallible");
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    Answer {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Request {
    let mut builder = axum::http::Request::builder().method(method).uri(path);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder
        .body(Body::from(body.to_owned()))
        .expect("test request")
}

async fn status(router: &Router, method: &str, path: &str) -> StatusCode {
    answer(router, request(method, path, &[], "")).await.status
}

#[derive(Default)]
struct Calls(Mutex<Vec<&'static str>>);

impl Calls {
    fn record(&self, call: &'static str) {
        self.0.lock().expect("calls").push(call);
    }

    fn seen(&self) -> Vec<&'static str> {
        self.0.lock().expect("calls").clone()
    }
}
