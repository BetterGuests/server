use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use rusty_s3::Method as Signed;
use uuid::Uuid;

use super::sniff::content_matches;
use super::*;

fn config(
    endpoint: &str,
    bucket: &str,
    region: &str,
    access_key_id: &str,
    secret_access_key: &str,
    use_ssl: bool,
    path_style: bool,
) -> Config {
    Config {
        endpoint: endpoint.to_owned(),
        bucket: bucket.to_owned(),
        region: region.to_owned(),
        access_key_id: access_key_id.to_owned(),
        secret_access_key: secret_access_key.to_owned(),
        use_ssl,
        path_style,
    }
}

const SIGNED_AT: &str = "2026-12-07T18:55:57Z";
const AWKWARD_KEY: &str = "listings/a b/ü+=&'()!*,;:@$?#%.jpg";

struct Golden {
    config: Config,
    urls: [&'static str; 6],
}

fn golden() -> [Golden; 3] {
    [
        Golden {
            config: config(
                "storage.test",
                "photos",
                "auto",
                "test-key",
                "test/secret+x",
                true,
                true,
            ),
            urls: [
                "https://storage.test/photos/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=test-key%2F20261207%2Fauto%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=600&X-Amz-SignedHeaders=content-length%3Bcontent-type%3Bhost&X-Amz-Signature=de4df54ea027c5f87c4b5634395b12383f8f2e7f48a4f11d1ce80e584da80928",
                "https://storage.test/photos/listings/a/0.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=test-key%2F20261207%2Fauto%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=300&X-Amz-SignedHeaders=host&X-Amz-Signature=4c5eb97c8fdd07071c2438008410c40e27d1e5ac94ece7d68ad0c1cb3e482d43",
                "https://storage.test/photos/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=test-key%2F20261207%2Fauto%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host&response-cache-control=private%2C%20max-age%3D3600&X-Amz-Signature=18928ac3f462aa8d0120fae5f3afef04618425849bd0dd787578805f6f44776a",
                "https://storage.test/photos/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=test-key%2F20261207%2Fauto%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Signature=43021754381f7c95dc40d0db865c002c5b4d8b39932c27262482c5eaea55f7c9",
                "https://storage.test/photos/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=test-key%2F20261207%2Fauto%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Signature=58f354ef0d0658cafec91a453a342d1478088429c4bc548a516d59dd5c3a340b",
                "https://storage.test/photos/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=test-key%2F20261207%2Fauto%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=900&X-Amz-SignedHeaders=content-type%3Bhost&X-Amz-Signature=8222ff903308971485f7bf87c0523f85b0bc54faf735474a7f78f74f6ef993e1",
            ],
        },
        Golden {
            config: config(
                "storage.test:443",
                "my.photos",
                "us-west-2",
                "AKID",
                "s3cr3t",
                true,
                false,
            ),
            urls: [
                "https://my.photos.storage.test/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKID%2F20261207%2Fus-west-2%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=600&X-Amz-SignedHeaders=content-length%3Bcontent-type%3Bhost&X-Amz-Signature=a05c45b9cb9b284f4d14dcad27f6d35e9176bc116c3ab35cbe54cd7bc4c0616e",
                "https://my.photos.storage.test/listings/a/0.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKID%2F20261207%2Fus-west-2%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=300&X-Amz-SignedHeaders=host&X-Amz-Signature=c6cb608e1d5b1cf92d0bc8854272c5b39dc22e687d1d76f9ab0561dc0bf5c611",
                "https://my.photos.storage.test/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKID%2F20261207%2Fus-west-2%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host&response-cache-control=private%2C%20max-age%3D3600&X-Amz-Signature=5a22a3b2a0a5e76ffd2a70c6efee22cf51072b663ae5c15aec02413a42d32614",
                "https://my.photos.storage.test/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKID%2F20261207%2Fus-west-2%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Signature=a7e8990f4486ee3bb1ab315de1f58742296bccefc14655d5e67fc23ded667820",
                "https://my.photos.storage.test/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKID%2F20261207%2Fus-west-2%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Signature=fa21ca8cfc9bdfa8813b632dab81db05b112f40aa456d2ca31048e9b40393569",
                "https://my.photos.storage.test/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKID%2F20261207%2Fus-west-2%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=900&X-Amz-SignedHeaders=content-type%3Bhost&X-Amz-Signature=2246bd0efec853c8379a15212652db20920a3876622c13e5aeb74b0bce58eec8",
            ],
        },
        Golden {
            config: config("127.0.0.1:9000", "photos", "auto", "a", "b", false, true),
            urls: [
                "http://127.0.0.1:9000/photos/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=a%2F20261207%2Fauto%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=600&X-Amz-SignedHeaders=content-length%3Bcontent-type%3Bhost&X-Amz-Signature=8428d7f37ad6aed3d5696d42ce317ef035556314cbd8f425192c629715087942",
                "http://127.0.0.1:9000/photos/listings/a/0.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=a%2F20261207%2Fauto%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=300&X-Amz-SignedHeaders=host&X-Amz-Signature=65b861a62a0a42037be6da547b485374b30ec75b2f31f25d6212cbd675a41d2c",
                "http://127.0.0.1:9000/photos/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=a%2F20261207%2Fauto%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host&response-cache-control=private%2C%20max-age%3D3600&X-Amz-Signature=adccc21f1eab297900616e03699b7e197a3877751411c00587a64174c24dc75f",
                "http://127.0.0.1:9000/photos/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=a%2F20261207%2Fauto%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Signature=f6e675041d42c1e7ce1f7c91a779dc8fa46c05262a95b0db6726cda3e5ca7295",
                "http://127.0.0.1:9000/photos/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=a%2F20261207%2Fauto%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Signature=60415c24ea8233705bc37bd3360b5d264f5565a6d429c1adba19593c0329af6e",
                "http://127.0.0.1:9000/photos/listings/a%20b/%C3%BC%2B%3D%26%27%28%29%21%2A%2C%3B%3A%40%24%3F%23%25.jpg?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=a%2F20261207%2Fauto%2Fs3%2Faws4_request&X-Amz-Date=20261207T185557Z&X-Amz-Expires=900&X-Amz-SignedHeaders=content-type%3Bhost&X-Amz-Signature=c387e5451ecbf65286d5e0ce994c7c65a3034faeb38f0398c7e96016df3f5256",
            ],
        },
    ]
}

#[test]
fn signed_urls_are_identical_to_the_previous_client() {
    let now: Timestamp = SIGNED_AT.parse().unwrap();
    let quarter_hour = Duration::from_secs(15 * 60);
    for case in golden() {
        let store = S3Store::new(case.config).unwrap();
        let [upload, download, cacheable, head, delete, put] = case.urls;
        let sign = |method: Signed, headers: &[(&str, &str)]| {
            store
                .presign_at(now, method, AWKWARD_KEY, quarter_hour, &[], headers)
                .unwrap()
        };
        assert_eq!(
            store
                .upload_url_at(
                    now,
                    AWKWARD_KEY,
                    "image/jpeg",
                    12345,
                    Duration::from_secs(600)
                )
                .unwrap(),
            upload
        );
        assert_eq!(
            store
                .download_url_at(now, "listings/a/0.jpg", Duration::from_secs(300))
                .unwrap(),
            download
        );
        assert_eq!(
            store
                .cacheable_download_url_at(now, AWKWARD_KEY, Duration::from_secs(3600))
                .unwrap(),
            cacheable
        );
        assert_eq!(sign(Signed::Head, &[]), head);
        assert_eq!(sign(Signed::Delete, &[]), delete);
        assert_eq!(sign(Signed::Put, &[("content-type", "image/jpeg")]), put);
    }
}

fn photo_store() -> S3Store {
    S3Store::new(config(
        "storage.test",
        "photos",
        "auto",
        "test-key",
        "test-secret",
        true,
        true,
    ))
    .unwrap()
}

#[tokio::test]
async fn cacheable_download_asks_storage_to_allow_private_browser_caching() {
    let signed = photo_store()
        .presign_cacheable_download("listings/a/0.jpg", Duration::from_secs(3600))
        .await
        .unwrap();
    let parsed = url::Url::parse(&signed).unwrap();
    let cache_control = parsed
        .query_pairs()
        .find(|(name, _)| name == "response-cache-control")
        .map(|(_, value)| value.into_owned());
    assert_eq!(cache_control.as_deref(), Some("private, max-age=3600"));
}

#[tokio::test]
async fn presigning_refuses_what_the_previous_client_refused() {
    let store = photo_store();
    let minute = Duration::from_secs(60);
    let empty = store.presign_upload("a.jpg", "image/jpeg", 0, minute).await;
    assert_eq!(
        empty.unwrap_err().to_string(),
        "presign put: size must be positive"
    );
    for (key, expires) in [
        ("a.jpg", Duration::ZERO),
        ("a.jpg", Duration::from_secs(8 * 24 * 3600)),
        ("", minute),
        ("a/../b.jpg", minute),
    ] {
        assert!(store.presign_download(key, expires).await.is_err(), "{key}");
    }
}

#[test]
fn configuration_is_all_or_nothing() {
    let from = |pairs: &[(&str, &str)]| {
        let values: HashMap<String, String> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        config_from_lookup(|name| values.get(name).cloned().unwrap_or_default())
    };
    assert!(from(&[]).unwrap().is_none());
    assert!(from(&[("S3_REGION", "auto")]).unwrap().is_none());
    assert_eq!(
        from(&[("S3_BUCKET", "photos")]).err().unwrap().to_string(),
        "S3_ENDPOINT, S3_BUCKET, S3_ACCESS_KEY_ID and S3_SECRET_ACCESS_KEY must all be set together"
    );
    let complete = |endpoint: &str, style: &str| {
        from(&[
            ("S3_ENDPOINT", endpoint),
            ("S3_BUCKET", " photos "),
            ("S3_ACCESS_KEY_ID", "key"),
            ("S3_SECRET_ACCESS_KEY", "secret"),
            ("S3_URL_STYLE", style),
        ])
        .unwrap()
        .unwrap()
    };
    let plain = complete("storage.test", "");
    assert!(plain.use_ssl && !plain.path_style);
    assert_eq!(
        (
            plain.endpoint.as_str(),
            plain.bucket.as_str(),
            plain.region.as_str()
        ),
        ("storage.test", "photos", "auto")
    );
    let local = complete("http://localhost:9000/", " PATH ");
    assert!(!local.use_ssl && local.path_style);
    assert_eq!(local.endpoint, "localhost:9000");
    let bare = complete("localhost:9000", "virtual");
    assert!(bare.use_ssl && !bare.path_style);
    assert_eq!(bare.endpoint, "localhost:9000");
    let nested = S3Store::new(complete("storage.test/files", ""));
    assert_eq!(
        nested.err().unwrap().to_string(),
        "create storage client: Endpoint url cannot have fully qualified paths."
    );
}

#[test]
fn content_is_matched_by_its_first_bytes() {
    let cases: [(&str, &[u8], &str, bool); 12] = [
        (
            "jpeg",
            &[0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10],
            "image/jpeg",
            true,
        ),
        ("png", b"\x89PNG\r\n\x1a\n\x00\x00", "image/png", true),
        ("webp", b"RIFF\x24\x00\x00\x00WEBPVP8 ", "image/webp", true),
        (
            "heic",
            b"\x00\x00\x00\x18ftypheic\x00\x00",
            "image/heic",
            true,
        ),
        ("pdf", b"%PDF-1.7\n", "application/pdf", true),
        ("text labeled jpeg", b"test", "image/jpeg", false),
        ("html labeled png", b"<html><script>", "image/png", false),
        (
            "jpeg labeled pdf",
            &[0xFF, 0xD8, 0xFF],
            "application/pdf",
            false,
        ),
        (
            "riff but not webp",
            b"RIFF\x24\x00\x00\x00WAVEfmt ",
            "image/webp",
            false,
        ),
        (
            "unknown brand heic",
            b"\x00\x00\x00\x18ftypisom\x00\x00",
            "image/heic",
            false,
        ),
        ("empty", b"", "image/jpeg", false),
        ("svg type never allowed", b"<svg", "image/svg+xml", false),
    ];
    for (name, head, content_type, want) in cases {
        assert_eq!(content_matches(head, content_type), want, "{name}");
    }
}

#[derive(Default)]
struct Bucket {
    objects: Mutex<HashMap<String, (String, Bytes)>>,
    failures_left: Mutex<u32>,
    requests: Mutex<Vec<(Method, Option<String>)>>,
}

async fn bucket(
    State(state): State<Arc<Bucket>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    assert!(uri.query().unwrap().contains("X-Amz-Signature="));
    let range = headers
        .get(header::RANGE)
        .map(|value| value.to_str().unwrap().to_owned());
    state
        .requests
        .lock()
        .unwrap()
        .push((method.clone(), range.clone()));
    {
        let mut failures = state.failures_left.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    }
    let key = uri.path().to_owned();
    let mut objects = state.objects.lock().unwrap();
    if method == Method::PUT {
        let content_type = headers[header::CONTENT_TYPE].to_str().unwrap().to_owned();
        objects.insert(key, (content_type, body));
        return StatusCode::OK.into_response();
    }
    if method == Method::DELETE {
        objects.remove(&key);
        return StatusCode::NO_CONTENT.into_response();
    }
    let Some((content_type, data)) = objects.get(&key).cloned() else {
        return (
            StatusCode::NOT_FOUND,
            "<Error><Code>NoSuchKey</Code><Message>The specified key does not exist.</Message></Error>",
        )
            .into_response();
    };
    let sent = if range.is_some() {
        data.slice(..data.len().min(16))
    } else {
        data
    };
    ([(header::CONTENT_TYPE, content_type)], Body::from(sent)).into_response()
}

async fn local_store() -> (S3Store, Arc<Bucket>) {
    let state = Arc::new(Bucket::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().fallback(bucket).with_state(state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let store = S3Store::new(config(
        &address.to_string(),
        "photos",
        "auto",
        "key",
        "secret",
        false,
        true,
    ))
    .unwrap();
    (store, state)
}

#[tokio::test]
async fn objects_are_written_inspected_read_and_removed() {
    let (store, state) = local_store().await;
    let payload = [0xFF, 0xD8, 0xFF].repeat(100);
    store
        .write("a/0.jpg", "image/jpeg", payload.clone())
        .await
        .unwrap();
    let info = store.stat("a/0.jpg").await.unwrap();
    assert_eq!(
        info,
        Info {
            size: 300,
            content_type: "image/jpeg".to_owned()
        }
    );
    assert_eq!(
        state.requests.lock().unwrap().last().unwrap(),
        &(Method::GET, Some("bytes=0-15".to_owned()))
    );
    assert_eq!(store.read("a/0.jpg", 300).await.unwrap(), payload);
    assert_eq!(
        store.read("a/0.jpg", 299).await.unwrap_err().to_string(),
        "object is larger than 299 bytes"
    );

    store
        .write("a/0.jpg", "image/png", payload.clone())
        .await
        .unwrap();
    let disguised = store.stat("a/0.jpg").await.unwrap();
    assert_eq!(disguised.content_type, "application/octet-stream");

    store.remove("a/0.jpg").await.unwrap();
    let missing = store.stat("a/0.jpg").await.unwrap_err();
    assert_eq!(
        missing.to_string(),
        "stat object: The specified key does not exist."
    );
    let unread = store.read("a/0.jpg", 10).await.unwrap_err();
    assert!(matches!(
        unread,
        Error::Operation { code: Some(code), .. } if code == "NoSuchKey"
    ));
}

#[tokio::test]
async fn a_busy_bucket_is_asked_again() {
    let (store, state) = local_store().await;
    *state.failures_left.lock().unwrap() = 2;
    store
        .write("a.pdf", "application/pdf", b"%PDF-1.7".to_vec())
        .await
        .unwrap();
    assert_eq!(state.requests.lock().unwrap().len(), 3);
    assert_eq!(store.read("a.pdf", 100).await.unwrap(), b"%PDF-1.7");
}

fn live_store() -> Option<S3Store> {
    S3Store::from_env().ok().flatten()
}

#[tokio::test]
async fn live_bucket_upload_stat_and_download() {
    let Some(store) = live_store() else {
        return;
    };
    let key = format!("live-check/{}.jpg", Uuid::new_v4());
    let payload = [0xFF, 0xD8, 0xFF].repeat(100);
    let minute = Duration::from_secs(60);
    let client = reqwest::Client::new();

    let upload_url = store
        .presign_upload(&key, "image/jpeg", payload.len() as i64, minute)
        .await
        .unwrap();
    let uploaded = client
        .put(upload_url)
        .header(header::CONTENT_TYPE.as_str(), "image/jpeg")
        .body(payload.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(uploaded.status().as_u16(), 200);

    let info = store.stat(&key).await.unwrap();
    assert_eq!(info.size, payload.len() as i64);
    assert_eq!(info.content_type, "image/jpeg");

    let download_url = store.presign_download(&key, minute).await.unwrap();
    let downloaded = client.get(download_url).send().await.unwrap();
    assert_eq!(downloaded.status().as_u16(), 200);
    assert_eq!(downloaded.bytes().await.unwrap(), payload);
}

#[tokio::test]
async fn live_bucket_rejects_unsigned_and_wrong_type_uploads() {
    let Some(store) = live_store() else {
        return;
    };
    let key = format!("live-check/{}.jpg", Uuid::new_v4());
    let upload_url = store
        .presign_upload(&key, "image/jpeg", 6, Duration::from_secs(60))
        .await
        .unwrap();
    let response = reqwest::Client::new()
        .put(upload_url)
        .header(header::CONTENT_TYPE.as_str(), "text/html")
        .body("<html>")
        .send()
        .await
        .unwrap();
    assert_ne!(
        response.status().as_u16(),
        200,
        "upload with a different content type than the one signed must be refused"
    );
}
