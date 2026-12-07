use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{Request, StatusCode};
use axum::response::Response;
use axum::routing::{any, put};
use axum::{Extension, Router};
use tower::ServiceExt;
use uuid::Uuid;

use super::super::*;
use crate::web::CurrentUser;

type Case = (fn() -> Error, StatusCode, Option<&'static str>);

#[derive(Default)]
struct StubShelf {
    failure: Option<fn() -> Error>,
    created: bool,
    owner: Mutex<Uuid>,
    stay: Mutex<Option<SavedStay>>,
}

impl StubShelf {
    fn outcome<T>(&self, owner_id: Uuid, value: T) -> Result<T, Error> {
        *self.owner.lock().unwrap() = owner_id;
        match self.failure {
            Some(failure) => Err(failure()),
            None => Ok(value),
        }
    }
}

#[async_trait]
impl Shelf for StubShelf {
    async fn list(&self, owner_id: Uuid) -> Result<Vec<Wishlist>, Error> {
        self.outcome(owner_id, Vec::new())
    }

    async fn save(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        draft: Draft,
    ) -> Result<(Wishlist, bool), Error> {
        let wishlist = Wishlist {
            id: wishlist_id,
            name: draft.name,
            ..Wishlist::default()
        };
        self.outcome(owner_id, (wishlist, self.created))
    }

    async fn rename(&self, owner_id: Uuid, _: Uuid, _: &str) -> Result<Wishlist, Error> {
        self.outcome(owner_id, Wishlist::default())
    }

    async fn delete(&self, owner_id: Uuid, _: Uuid) -> Result<(), Error> {
        self.outcome(owner_id, ())
    }

    async fn add_stay(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        stay: SavedStay,
    ) -> Result<Wishlist, Error> {
        *self.stay.lock().unwrap() = Some(stay);
        let wishlist = Wishlist {
            id: wishlist_id,
            ..Wishlist::default()
        };
        self.outcome(owner_id, wishlist)
    }

    async fn remove_stay(&self, owner_id: Uuid, _: Uuid, _: Uuid) -> Result<(), Error> {
        self.outcome(owner_id, ())
    }

    async fn remove_everywhere(&self, owner_id: Uuid, _: Uuid) -> Result<(), Error> {
        self.outcome(owner_id, ())
    }

    async fn import(&self, owner_id: Uuid, _: Vec<Upload>) -> Result<Vec<Wishlist>, Error> {
        self.outcome(owner_id, Vec::new())
    }
}

fn state(shelf: &Arc<StubShelf>) -> State<Arc<dyn Shelf>> {
    State(shelf.clone())
}

async fn body_of(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

async fn save(shelf: &Arc<StubShelf>, owner: Uuid, body: impl Into<Body>) -> Response {
    save_wishlist(
        state(shelf),
        CurrentUser(owner),
        Path(Uuid::new_v4().to_string()),
        body.into(),
    )
    .await
}

#[tokio::test]
async fn save_answers_created_only_for_a_new_wishlist() {
    let owner = Uuid::new_v4();
    for (created, status) in [(true, StatusCode::CREATED), (false, StatusCode::OK)] {
        let shelf = Arc::new(StubShelf {
            created,
            ..StubShelf::default()
        });
        let response = save(&shelf, owner, r#"{"name":"Lake"}"#).await;
        assert_eq!(response.status(), status);
        assert_eq!(*shelf.owner.lock().unwrap(), owner);
        let body = body_of(response).await;
        assert!(body.contains(r#""stays":[]"#), "{body}");
    }
}

#[tokio::test]
async fn the_owner_comes_from_the_sign_in_and_never_the_body() {
    let shelf = Arc::new(StubShelf::default());
    let body = format!(r#"{{"name":"Lake","account_id":"{}"}}"#, Uuid::new_v4());
    let response = save(&shelf, Uuid::new_v4(), body).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(shelf.owner.lock().unwrap().is_nil());
}

#[tokio::test]
async fn signed_out_requests_are_refused() {
    let shelf: Arc<dyn Shelf> = Arc::new(StubShelf::default());
    for (name, endpoint) in [
        ("list", any(list_wishlists)),
        ("save", any(save_wishlist)),
        ("rename", any(rename_wishlist)),
        ("delete", any(delete_wishlist)),
        ("add", any(add_wishlist_stay)),
        ("remove", any(remove_wishlist_stay)),
        ("everywhere", any(remove_stay_everywhere)),
        ("import", any(import_wishlists)),
    ] {
        let response = Router::new()
            .route("/", endpoint)
            .with_state(shelf.clone())
            .oneshot(Request::new(Body::from("{}")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{name}");
    }
}

#[tokio::test]
async fn a_stay_can_be_saved_with_no_body() {
    let shelf = Arc::new(StubShelf::default());
    let listing_id = Uuid::new_v4();
    let router = Router::new()
        .route("/{wishlist_id}/{listing_id}", put(add_wishlist_stay))
        .with_state(shelf.clone() as Arc<dyn Shelf>)
        .layer(Extension(CurrentUser(Uuid::new_v4())));
    let request = Request::put(format!("/{}/{listing_id}", Uuid::new_v4()))
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let stay = shelf.stay.lock().unwrap().unwrap();
    assert_eq!(stay.listing_id, listing_id);
    assert_eq!(stay.saved_at, None);
}

#[tokio::test]
async fn errors_carry_a_status_and_code() {
    let cases: [Case; 7] = [
        (
            || Error::InvalidWishlist,
            StatusCode::BAD_REQUEST,
            Some("invalid_request"),
        ),
        (
            || Error::InvalidName,
            StatusCode::BAD_REQUEST,
            Some("invalid_wishlist_name"),
        ),
        (
            || Error::WishlistNotFound,
            StatusCode::NOT_FOUND,
            Some("wishlist_not_found"),
        ),
        (
            || Error::ListingNotFound,
            StatusCode::NOT_FOUND,
            Some("listing_not_found"),
        ),
        (
            || Error::TooManyWishlists,
            StatusCode::CONFLICT,
            Some("wishlist_limit"),
        ),
        (
            || Error::WishlistFull,
            StatusCode::CONFLICT,
            Some("wishlist_full"),
        ),
        (
            || Error::Other(anyhow::anyhow!("database password wrong")),
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
        ),
    ];
    for (failure, status, code) in cases {
        let shelf = Arc::new(StubShelf {
            failure: Some(failure),
            ..StubShelf::default()
        });
        let response = delete_wishlist(
            state(&shelf),
            CurrentUser(Uuid::new_v4()),
            Path(Uuid::new_v4().to_string()),
        )
        .await;
        assert_eq!(response.status(), status);
        let body: serde_json::Value = serde_json::from_str(&body_of(response).await).unwrap();
        assert_eq!(body["code"].as_str(), code);
        assert!(!body["error"].as_str().unwrap().contains("password"));
    }
}

#[tokio::test]
async fn malformed_ids_read_as_missing() {
    let shelf = Arc::new(StubShelf::default());
    let owner = CurrentUser(Uuid::new_v4());
    let response = delete_wishlist(state(&shelf), owner, Path("nope".to_owned())).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let path = Path((Uuid::new_v4().to_string(), "nope".to_owned()));
    let response = add_wishlist_stay(state(&shelf), owner, path, Body::empty()).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_body_over_the_limit_or_with_more_after_it_is_refused() {
    let shelf = Arc::new(StubShelf::default());
    let long = "a".repeat(4 << 20);
    for (body, status, message) in [
        (
            format!(r#"{{"name":"{long}"}}"#),
            StatusCode::PAYLOAD_TOO_LARGE,
            "that request is too large",
        ),
        (
            format!(r#"{{"name":"Lake"}}{long}"#),
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        ),
        (
            "{} {}".to_owned(),
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        ),
        (
            r#"{"stays":[["x"]]}"#.to_owned(),
            StatusCode::BAD_REQUEST,
            "invalid JSON request",
        ),
        (
            r#"{"created_at":"2026-01-01 00:00:00Z"}"#.to_owned(),
            StatusCode::BAD_REQUEST,
            "invalid JSON request",
        ),
        (
            String::new(),
            StatusCode::BAD_REQUEST,
            "invalid JSON request",
        ),
    ] {
        let response = save(&shelf, Uuid::new_v4(), body).await;
        assert_eq!(response.status(), status);
        let body = body_of(response).await;
        assert!(body.contains(message), "{body}");
    }
}
