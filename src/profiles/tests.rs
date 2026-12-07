use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::routing::{get, post};
use tower::ServiceExt;

use super::public::shortest_number;
use super::service::banner_key_prefix;
use super::*;
use crate::testing;
use crate::web::CurrentUser;

#[derive(Clone, Copy)]
enum Failure {
    Disabled,
    Rejected,
    InvalidKey,
    NotUploaded,
    Database,
}

struct StubService(Option<Failure>);

impl StubService {
    fn check(&self) -> Result<(), Error> {
        Err(match self.0 {
            None => return Ok(()),
            Some(Failure::Disabled) => Error::UploadsDisabled,
            Some(Failure::Rejected) => Error::BannerRejected,
            Some(Failure::InvalidKey) => Error::InvalidBannerKey,
            Some(Failure::NotUploaded) => Error::BannerNotUploaded,
            Some(Failure::Database) => Error::Database("database down", sqlx::Error::PoolTimedOut),
        })
    }
}

#[async_trait]
impl BannerManager for StubService {
    async fn banner(&self, _: Uuid) -> Result<Banner, Error> {
        self.check()?;
        Ok(Banner {
            url: "https://view.test/a".into(),
        })
    }

    async fn request_banner_upload(&self, _: Uuid, _: &str, _: i64) -> Result<UploadTicket, Error> {
        self.check()?;
        Ok(UploadTicket::default())
    }

    async fn save_banner(&self, user_id: Uuid, _: &str) -> Result<Banner, Error> {
        self.banner(user_id).await
    }

    async fn remove_banner(&self, _: Uuid) -> Result<(), Error> {
        self.check()
    }
}

async fn serve(
    failure: Option<Failure>,
    authenticated: bool,
    method: &str,
    path: &str,
    body: &str,
) -> (u16, String) {
    let handlers = Arc::new(ProfileHandlers {
        banners: Arc::new(StubService(failure)),
        public: None,
    });
    let app = Router::new()
        .route(
            "/profile/banner",
            get(get_banner).put(save_banner).delete(remove_banner),
        )
        .route("/profile/banner/upload", post(request_upload))
        .route("/profile", get(get_own_profile))
        .route("/users/{user_id}", get(get_public_profile))
        .with_state(handlers);
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    if authenticated {
        request.extensions_mut().insert(CurrentUser(Uuid::new_v4()));
    }
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

const UPLOAD: &str = r#"{"content_type":"image/jpeg","size_bytes":10}"#;
const SAVE: &str = r#"{"banner_key":"a"}"#;

#[tokio::test]
async fn handlers_require_authentication() {
    for (method, path, body) in [
        ("GET", "/profile/banner", ""),
        ("POST", "/profile/banner/upload", UPLOAD),
        ("PUT", "/profile/banner", SAVE),
        ("DELETE", "/profile/banner", ""),
        ("GET", "/profile", ""),
    ] {
        let (status, _) = serve(None, false, method, path, body).await;
        assert_eq!(status, 401, "{method} {path}");
    }
}

#[tokio::test]
async fn handlers_succeed() {
    for (method, path, body, want) in [
        ("GET", "/profile/banner", "", 200),
        ("POST", "/profile/banner/upload", UPLOAD, 201),
        ("PUT", "/profile/banner", SAVE, 200),
        ("DELETE", "/profile/banner", "", 204),
    ] {
        let (status, _) = serve(None, true, method, path, body).await;
        assert_eq!(status, want, "{method} {path}");
    }
}

#[tokio::test]
async fn handlers_reject_malformed_bodies() {
    for body in [
        "",
        "{",
        r#"{"unknown":1}"#,
        r#"{"banner_key":"a"}{"banner_key":"b"}"#,
    ] {
        let (status, _) = serve(None, true, "PUT", "/profile/banner", body).await;
        assert_eq!(status, 400, "{body}");
    }
}

#[tokio::test]
async fn service_errors_map_to_status_codes() {
    for (failure, want) in [
        (Failure::Disabled, 503),
        (Failure::Rejected, 400),
        (Failure::InvalidKey, 400),
        (Failure::NotUploaded, 400),
        (Failure::Database, 500),
    ] {
        let (status, body) = serve(Some(failure), true, "PUT", "/profile/banner", SAVE).await;
        assert_eq!(status, want);
        assert!(!body.contains("database"), "internal error detail leaked");
    }
}

#[tokio::test]
async fn profiles_without_a_public_reader_are_not_found() {
    let path = format!("/users/{}", Uuid::new_v4());
    for path in [path.as_str(), "/users/nope", "/profile"] {
        let (status, body) = serve(None, true, "GET", path, "").await;
        assert_eq!(
            (status, body.as_str()),
            (404, "{\"error\":\"profile not found\"}\n")
        );
    }
}

#[test]
fn whole_averages_are_written_without_a_fraction() {
    #[derive(Serialize)]
    struct Average(#[serde(serialize_with = "shortest_number")] f64);

    for (average, want) in [(0.0, "0"), (4.0, "4"), (4.5, "4.5")] {
        assert_eq!(serde_json::to_string(&Average(average)).unwrap(), want);
    }
}

#[derive(Default)]
struct StubObjects {
    info: ObjectInfo,
    missing: bool,
    removed: Mutex<Vec<String>>,
}

#[async_trait]
impl ObjectStore for StubObjects {
    async fn presign_upload(
        &self,
        key: &str,
        _: &str,
        _: i64,
        _: Duration,
    ) -> anyhow::Result<String> {
        Ok(format!("https://upload.test/{key}"))
    }

    async fn presign_download(&self, key: &str, _: Duration) -> anyhow::Result<String> {
        Ok(format!("https://view.test/{key}"))
    }

    async fn stat(&self, _: &str) -> anyhow::Result<ObjectInfo> {
        if self.missing {
            anyhow::bail!("missing");
        }
        Ok(self.info.clone())
    }

    async fn remove(&self, key: &str) -> anyhow::Result<()> {
        self.removed.lock().unwrap().push(key.to_owned());
        Ok(())
    }
}

#[derive(Default)]
struct StubStore(Mutex<String>);

impl StubStore {
    fn key(&self) -> String {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait]
impl Store for StubStore {
    async fn banner_key(&self, _: Uuid) -> Result<String, Error> {
        Ok(self.key())
    }

    async fn set_banner_key(&self, _: Uuid, key: &str) -> Result<(), Error> {
        *self.0.lock().unwrap() = key.to_owned();
        Ok(())
    }
}

fn service(store: &Arc<StubStore>, objects: &Arc<StubObjects>) -> ProfileService {
    ProfileService::new(store.clone(), Some(objects.clone()))
}

#[tokio::test]
async fn requesting_a_banner_upload_rejects_bad_files() {
    for (name, content_type, size) in [
        ("unknown type", "application/pdf", 1000),
        ("gif", "image/gif", 1000),
        ("empty", "image/jpeg", 0),
        ("too large", "image/jpeg", MAX_BANNER_BYTES + 1),
    ] {
        let refused = service(&Arc::default(), &Arc::default())
            .request_banner_upload(Uuid::new_v4(), content_type, size)
            .await;
        assert!(matches!(refused, Err(Error::BannerRejected)), "{name}");
    }
}

#[tokio::test]
async fn the_banner_upload_key_is_scoped_to_the_user() {
    let user = Uuid::new_v4();
    let ticket = service(&Arc::default(), &Arc::default())
        .request_banner_upload(user, "image/jpeg", 2000)
        .await
        .unwrap();
    assert!(ticket.banner_key.starts_with(&format!("banners/{user}/")));
    assert!(ticket.banner_key.ends_with(".jpg"));
    assert_eq!(ticket.expires_in, 600);
    assert_eq!(ticket.max_bytes, 5_242_880);
}

#[tokio::test]
async fn uploads_are_disabled_without_an_object_store() {
    let service = ProfileService::new(Arc::new(StubStore::default()), None);
    let refused = service
        .request_banner_upload(Uuid::new_v4(), "image/jpeg", 10)
        .await;
    assert!(matches!(refused, Err(Error::UploadsDisabled)));
    assert_eq!(service.banner(Uuid::new_v4()).await.unwrap().url, "");
}

#[tokio::test]
async fn saving_rejects_another_users_key() {
    let other = format!("banners/{}/a.jpg", Uuid::new_v4());
    for pattern in [
        other.as_str(),
        "banners/",
        "listings/x/y.jpg",
        "banners/%s/../other.jpg",
        "banners/%s/nested/a.jpg",
    ] {
        let user = Uuid::new_v4();
        let key = pattern.replace("%s", &user.to_string());
        let refused = service(&Arc::default(), &Arc::default())
            .save_banner(user, &key)
            .await;
        assert!(matches!(refused, Err(Error::InvalidBannerKey)), "{key}");
    }
}

#[tokio::test]
async fn saving_requires_an_uploaded_object() {
    let user = Uuid::new_v4();
    let objects = Arc::new(StubObjects {
        missing: true,
        ..StubObjects::default()
    });
    let key = banner_key_prefix(user) + "a.jpg";
    let refused = service(&Arc::default(), &objects)
        .save_banner(user, &key)
        .await;
    assert!(matches!(refused, Err(Error::BannerNotUploaded)));
}

#[tokio::test]
async fn saving_discards_an_object_with_the_wrong_type_or_size() {
    for (size, content_type) in [
        (100, "text/html"),
        (MAX_BANNER_BYTES + 1, "image/jpeg"),
        (0, "image/jpeg"),
    ] {
        let user = Uuid::new_v4();
        let objects = Arc::new(StubObjects {
            info: ObjectInfo {
                size,
                content_type: content_type.into(),
            },
            ..StubObjects::default()
        });
        let store = Arc::new(StubStore::default());
        let key = banner_key_prefix(user) + "a.jpg";
        let refused = service(&store, &objects).save_banner(user, &key).await;
        assert!(matches!(refused, Err(Error::BannerRejected)));
        assert_eq!(store.key(), "");
        assert_eq!(*objects.removed.lock().unwrap(), [key]);
    }
}

#[tokio::test]
async fn saving_replaces_and_removes_the_previous_object() {
    let user = Uuid::new_v4();
    let previous = banner_key_prefix(user) + "old.jpg";
    let next = banner_key_prefix(user) + "new.jpg";
    let objects = Arc::new(StubObjects {
        info: ObjectInfo {
            size: 1000,
            content_type: "image/jpeg".into(),
        },
        ..StubObjects::default()
    });
    let store = Arc::new(StubStore(Mutex::new(previous.clone())));
    let banner = service(&store, &objects)
        .save_banner(user, &next)
        .await
        .unwrap();
    assert_eq!(store.key(), next);
    assert_eq!(banner.url, format!("https://view.test/{next}"));
    assert_eq!(*objects.removed.lock().unwrap(), [previous]);
}

#[tokio::test]
async fn removing_clears_the_key_and_the_object() {
    let user = Uuid::new_v4();
    let objects = Arc::new(StubObjects::default());
    let store = Arc::new(StubStore(Mutex::new(banner_key_prefix(user) + "a.jpg")));
    let service = service(&store, &objects);
    service.remove_banner(user).await.unwrap();
    assert_eq!(store.key(), "");
    assert_eq!(objects.removed.lock().unwrap().len(), 1);
    service.remove_banner(user).await.unwrap();
}

#[tokio::test]
async fn the_banner_is_empty_when_none_is_set() {
    let banner = service(&Arc::default(), &Arc::default())
        .banner(Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(banner.url, "");
}

#[tokio::test]
async fn public_profiles_come_from_the_database() {
    let (Some(pool), Some(admin)) = (testing::pool().await, testing::superuser_pool().await) else {
        return;
    };
    let guest = testing::signed_up_account(&pool).await;
    let deleted = testing::signed_up_account(&pool).await;
    sqlx::query(
        "INSERT INTO app.account_names (account_id, display_name) VALUES ($1, 'Riley'), ($2, 'Gone')",
    )
    .bind(guest)
    .bind(deleted)
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query("INSERT INTO app.account_deletions (account_id) VALUES ($1)")
        .bind(deleted)
        .execute(&admin)
        .await
        .unwrap();
    let store = Arc::new(PostgresProfileStore::new(pool));
    let service = PublicProfileService::new(store.clone(), None);

    let found = service.public(guest).await.unwrap();
    assert_eq!(found.name, "Riley");
    assert!(found.listing_ids.is_empty());
    assert_eq!(found.guest_reviews.count, 0);
    for missing in [deleted, Uuid::new_v4()] {
        assert!(matches!(
            service.public(missing).await,
            Err(Error::ProfileNotFound)
        ));
    }

    assert_eq!(store.banner_key(guest).await.unwrap(), "");
    store.set_banner_key(guest, "banners/a.jpg").await.unwrap();
    assert_eq!(store.banner_key(guest).await.unwrap(), "banners/a.jpg");
    store.set_banner_key(guest, "").await.unwrap();
    assert_eq!(store.banner_key(guest).await.unwrap(), "");
    assert_eq!(store.banner_key(Uuid::new_v4()).await.unwrap(), "");
}
