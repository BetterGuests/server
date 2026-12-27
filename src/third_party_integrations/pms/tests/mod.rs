mod personal_tokens;
mod quotes;
mod service;
mod signin;
mod sources;
mod sync;
mod tokens;
mod wiring;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::to_bytes;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::future::BoxFuture;
use tokio::time::Instant;
use uuid::Uuid;

use super::*;
use crate::listings::{HostListing, HostListingReader};

#[derive(Clone, Default)]
struct Seen {
    method: String,
    path: String,
    query: String,
    headers: HeaderMap,
    body: String,
}

impl Seen {
    fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    }
}

type Log = Arc<Mutex<Vec<Seen>>>;

async fn serve(
    answer: impl Fn(&Seen) -> Response + Clone + Send + Sync + 'static,
) -> (String, Log) {
    let log: Log = Log::default();
    let recorded = log.clone();
    let router = Router::new().fallback(move |request: Request| {
        let recorded = recorded.clone();
        let answer = answer.clone();
        async move {
            let (parts, body) = request.into_parts();
            let body = to_bytes(body, 1 << 20).await.unwrap_or_default();
            let seen = Seen {
                method: parts.method.to_string(),
                path: parts.uri.path().to_owned(),
                query: parts.uri.query().unwrap_or_default().to_owned(),
                headers: parts.headers,
                body: String::from_utf8_lossy(&body).into_owned(),
            };
            let response = answer(&seen);
            recorded.lock().unwrap().push(seen);
            response
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, log)
}

async fn api_answering(answers: &[(&'static str, &'static str)]) -> (String, Log) {
    let answers: HashMap<&str, &str> = answers.iter().copied().collect();
    serve(move |seen| match answers.get(seen.path.as_str()) {
        Some(body) => body.to_string().into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    })
    .await
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

fn secret(value: &str) -> Credentials {
    Credentials {
        account: String::new(),
        secret: value.to_owned(),
    }
}

fn account(account: &str, secret: &str) -> Credentials {
    Credentials {
        account: account.to_owned(),
        secret: secret.to_owned(),
    }
}

struct SourceStub(Vec<Property>);

#[async_trait]
impl Source for SourceStub {
    async fn properties(&self, _: &Credentials, _: Instant) -> Result<Vec<Property>, Error> {
        Ok(self.0.clone())
    }
}

struct OwnedStub(Vec<HostListing>);

#[async_trait]
impl HostListingReader for OwnedStub {
    async fn list_for_host(&self, _: Uuid) -> Result<Vec<HostListing>, listings::Error> {
        Ok(self.0.clone())
    }
}

#[derive(Default)]
struct WriterStub {
    created: Mutex<Vec<CreateListingInput>>,
    prices: Mutex<Vec<i64>>,
    photos: Mutex<Vec<String>>,
    published: Mutex<Vec<(Uuid, usize)>>,
    refuse: Option<fn() -> listings::Error>,
}

impl WriterStub {
    fn created(&self) -> Vec<CreateListingInput> {
        self.created.lock().unwrap().clone()
    }
}

#[async_trait]
impl DraftWriter for WriterStub {
    async fn create_listing(
        &self,
        _: Uuid,
        input: CreateListingInput,
    ) -> Result<Listing, listings::Error> {
        if let Some(refuse) = self.refuse {
            return Err(refuse());
        }
        self.created.lock().unwrap().push(input);
        Ok(Listing {
            id: Uuid::new_v4(),
            ..Listing::default()
        })
    }

    async fn set_price(&self, _: Uuid, _: Uuid, cents: i64) -> Result<Setup, listings::Error> {
        self.prices.lock().unwrap().push(cents);
        Ok(Setup::default())
    }

    async fn import_photo(
        &self,
        _: Uuid,
        _: Uuid,
        _: &str,
        data: Vec<u8>,
    ) -> Result<(), listings::Error> {
        self.photos
            .lock()
            .unwrap()
            .push(String::from_utf8_lossy(&data).into_owned());
        Ok(())
    }

    async fn publish(&self, _: Uuid, listing_id: Uuid) -> Result<(), listings::Error> {
        let photos_in = self.photos.lock().unwrap().len();
        self.published.lock().unwrap().push((listing_id, photos_in));
        Ok(())
    }
}

#[derive(Default)]
struct FetcherStub {
    busy_once: Mutex<Vec<String>>,
}

#[async_trait]
impl PhotoFetcher for FetcherStub {
    async fn fetch(&self, address: &str) -> Result<(Vec<u8>, String), BoxError> {
        if address.ends_with("broken") {
            return Err(PhotoError::Status(404).into());
        }
        let mut busy_once = self.busy_once.lock().unwrap();
        if address.ends_with("busy") && !busy_once.iter().any(|seen| seen == address) {
            busy_once.push(address.to_owned());
            return Err(PhotoError::Status(503).into());
        }
        Ok((address.as_bytes().to_vec(), "image/jpeg".to_owned()))
    }
}

type Work = Arc<Mutex<Vec<BoxFuture<'static, ()>>>>;

fn import_service(
    provider: ProviderName,
    source: Arc<dyn Source>,
    owned: Vec<HostListing>,
    writer: Arc<WriterStub>,
) -> (ImportService, Work) {
    let work = Work::default();
    let queued = work.clone();
    let service = ImportService::new(
        HashMap::from([(provider, source)]),
        Arc::new(OwnedStub(owned)),
        writer,
        Arc::new(FetcherStub::default()),
    )
    .with_background(move |job| queued.lock().unwrap().push(job));
    (service, work)
}

async fn run(work: &Work) {
    let jobs: Vec<_> = work.lock().unwrap().drain(..).collect();
    for job in jobs {
        job.await;
    }
}
