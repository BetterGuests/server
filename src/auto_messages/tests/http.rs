use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::routing::{get, put};
use tower::ServiceExt;
use uuid::Uuid;

use super::super::http::MAX_BODY_BYTES;
use super::super::*;
use crate::web::CurrentUser;

const VALID: &str =
    r#"{"name":"Hi","trigger":"check_in_day","body":"Hello","private":false,"enabled":true}"#;

#[derive(Clone, Copy)]
enum Failure {
    ListingNotFound,
    MessageNotFound,
    TooMany,
    Invalid,
}

#[derive(Default)]
struct Stub {
    failure: Option<Failure>,
    listing_id: Mutex<Option<Option<Uuid>>>,
}

impl Stub {
    fn check(&self) -> Result<(), Error> {
        Err(match self.failure {
            None => return Ok(()),
            Some(Failure::ListingNotFound) => Error::ListingNotFound,
            Some(Failure::MessageNotFound) => Error::MessageNotFound,
            Some(Failure::TooMany) => Error::TooMany,
            Some(Failure::Invalid) => Error::InvalidMessage(String::new()),
        })
    }
}

#[async_trait]
impl Manager for Stub {
    async fn overview(&self, _: Uuid, _: Option<Uuid>) -> Result<Overview, Error> {
        self.check().map(|()| Overview::default())
    }

    async fn create(
        &self,
        _: Uuid,
        listing_id: Option<Uuid>,
        _: Input,
    ) -> Result<AutoMessage, Error> {
        *self.listing_id.lock().unwrap() = Some(listing_id);
        self.check().map(|()| AutoMessage::default())
    }

    async fn update(
        &self,
        _: Uuid,
        listing_id: Option<Uuid>,
        _: Uuid,
        _: Input,
    ) -> Result<AutoMessage, Error> {
        *self.listing_id.lock().unwrap() = Some(listing_id);
        self.check().map(|()| AutoMessage::default())
    }

    async fn delete(&self, _: Uuid, _: Option<Uuid>, _: Uuid) -> Result<(), Error> {
        self.check()
    }
}

fn app(stub: Arc<Stub>) -> Router {
    let collection = get(list_auto_messages).post(create_auto_message);
    let item = put(update_auto_message).delete(delete_auto_message);
    Router::new()
        .route("/listings/{listing_id}", collection.clone())
        .route("/listings/{listing_id}/{auto_message_id}", item.clone())
        .route("/host", collection)
        .route("/host/{auto_message_id}", item)
        .with_state(Arc::new(AutoMessageApi::new(stub)))
}

async fn send(
    stub: Arc<Stub>,
    method: Method,
    path: &str,
    body: String,
    signed_in: bool,
) -> StatusCode {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body))
        .unwrap();
    if signed_in {
        request.extensions_mut().insert(CurrentUser(Uuid::new_v4()));
    }
    app(stub).oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn handlers_map_failures_to_statuses() {
    let listing = format!("/listings/{}", Uuid::new_v4());
    let message = format!("{listing}/{}", Uuid::new_v4());
    let valid = || VALID.to_owned();
    let oversized = format!(r#"{{"body":"{}"}}"#, "a".repeat(MAX_BODY_BYTES));
    let cases = [
        (
            "list",
            Method::GET,
            &listing,
            String::new(),
            true,
            None,
            200,
        ),
        (
            "signed out",
            Method::GET,
            &listing,
            String::new(),
            false,
            None,
            401,
        ),
        (
            "someone else's listing",
            Method::POST,
            &listing,
            valid(),
            true,
            Some(Failure::ListingNotFound),
            404,
        ),
        (
            "someone else's message",
            Method::PUT,
            &message,
            valid(),
            true,
            Some(Failure::MessageNotFound),
            404,
        ),
        (
            "deleting someone else's message",
            Method::DELETE,
            &message,
            String::new(),
            true,
            Some(Failure::MessageNotFound),
            404,
        ),
        ("created", Method::POST, &listing, valid(), true, None, 201),
        (
            "deleted",
            Method::DELETE,
            &message,
            String::new(),
            true,
            None,
            204,
        ),
        (
            "too many",
            Method::POST,
            &listing,
            valid(),
            true,
            Some(Failure::TooMany),
            409,
        ),
        (
            "invalid",
            Method::POST,
            &listing,
            valid(),
            true,
            Some(Failure::Invalid),
            400,
        ),
        (
            "unknown field",
            Method::POST,
            &listing,
            r#"{"host_id":"x"}"#.to_owned(),
            true,
            None,
            400,
        ),
        (
            "two objects",
            Method::POST,
            &listing,
            VALID.repeat(2),
            true,
            None,
            400,
        ),
        (
            "oversized",
            Method::POST,
            &listing,
            oversized,
            true,
            None,
            400,
        ),
    ];
    for (name, method, path, body, signed_in, failure, want) in cases {
        let stub = Arc::new(Stub {
            failure,
            ..Stub::default()
        });
        let status = send(stub, method, path, body, signed_in).await;
        assert_eq!(status.as_u16(), want, "{name}");
    }
    let status = send(
        Arc::default(),
        Method::GET,
        "/listings/nope",
        String::new(),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "bad listing id");
}

#[tokio::test]
async fn routes_without_a_listing_manage_the_hosts_own_messages() {
    let stub = Arc::new(Stub::default());
    let status = send(stub.clone(), Method::POST, "/host", VALID.to_owned(), true).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(*stub.listing_id.lock().unwrap(), Some(None));

    let listing_id = Uuid::new_v4();
    let path = format!("/listings/{listing_id}");
    send(stub.clone(), Method::POST, &path, VALID.to_owned(), true).await;
    assert_eq!(*stub.listing_id.lock().unwrap(), Some(Some(listing_id)));
}
