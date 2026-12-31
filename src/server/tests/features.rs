use std::time::Duration;

use super::*;
use crate::server::routes;
use crate::{listings, object_store};

#[tokio::test]
async fn smart_search_is_reported_off_and_has_no_route() {
    let router = routes(&bare());
    let listed = answer(&router, request("GET", "/api/v1/features", &[], "")).await;
    assert_eq!(listed.body, "{\"smart_search\":false}\n");
    assert_eq!(listed.headers[header::CONTENT_TYPE], "application/json");
    let search = request("POST", "/api/v1/search/interpret", &[], "junk");
    assert_eq!(answer(&router, search).await.status, StatusCode::NOT_FOUND);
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
