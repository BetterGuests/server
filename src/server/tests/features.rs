use std::time::Duration;

use super::*;
use crate::server::routes;
use crate::{listings, object_store, search_assist};

struct NeverAsked;

#[async_trait]
impl search_assist::Interpreter for NeverAsked {
    async fn interpret(
        &self,
        _: search_assist::Query,
    ) -> Result<search_assist::Interpretation, search_assist::Error> {
        unreachable!("an unreadable request never reaches the interpreter")
    }
}

#[tokio::test]
async fn features_and_the_search_route_follow_the_smart_search_toggle() {
    for (on, features, searched) in [
        (false, r#"{"smart_search":false}"#, StatusCode::NOT_FOUND),
        (true, r#"{"smart_search":true}"#, StatusCode::BAD_REQUEST),
    ] {
        let mut deps = bare();
        deps.search_assist =
            on.then(|| Arc::new(NeverAsked) as Arc<dyn search_assist::Interpreter>);
        let router = routes(&deps);
        let listed = answer(&router, request("GET", "/api/v1/features", &[], "")).await;
        assert_eq!(listed.body, format!("{features}\n"));
        assert_eq!(listed.headers[header::CONTENT_TYPE], "application/json");
        let search = request("POST", "/api/v1/search/interpret", &[], "junk");
        assert_eq!(answer(&router, search).await.status, searched);
    }
}

#[derive(Default)]
struct Cacheable(Calls);

#[async_trait]
impl object_store::Store for Cacheable {
    async fn presign_upload(
        &self,
        _: &str,
        _: &str,
        _: i64,
        _: Duration,
    ) -> Result<String, object_store::Error> {
        unreachable!("only downloads are signed here")
    }

    async fn presign_download(&self, _: &str, _: Duration) -> Result<String, object_store::Error> {
        unreachable!("photos use cacheable links")
    }

    async fn presign_cacheable_download(
        &self,
        key: &str,
        _: Duration,
    ) -> Result<String, object_store::Error> {
        self.0.record("signed");
        Ok(format!("https://storage.test/cacheable/{key}"))
    }

    async fn stat(&self, _: &str) -> Result<object_store::Info, object_store::Error> {
        unreachable!("only downloads are signed here")
    }

    async fn read(&self, _: &str, _: u64) -> Result<Vec<u8>, object_store::Error> {
        unreachable!("only downloads are signed here")
    }

    async fn write(&self, _: &str, _: &str, _: Vec<u8>) -> Result<(), object_store::Error> {
        unreachable!("only downloads are signed here")
    }
}

#[tokio::test]
async fn listing_photos_use_one_cacheable_link_per_photo() {
    let store = Arc::new(Cacheable::default());
    let photos = listings::listing_objects_from(store.clone());
    for _ in 0..3 {
        let url = photos
            .presign_download("listings/a/0.jpg", Duration::from_secs(3600))
            .await
            .expect("a link");
        assert_eq!(url, "https://storage.test/cacheable/listings/a/0.jpg");
    }
    assert_eq!(store.0.seen(), ["signed"]);
}
