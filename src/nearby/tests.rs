use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tower::ServiceExt;

use super::service::category;
use super::*;
use crate::agent_oauth::go_url::QueryValues;

const USER_AGENT: &str = "BetterGuests-Test/1.0";
const API_KEY: &str = "secret-test-key";
const HOME: Point = Point {
    latitude: 20.7,
    longitude: -156.45,
};

fn drinks() -> Category {
    category("drinks").unwrap()
}

struct Located(Result<Point, Error>);

#[async_trait]
impl LocationReader for Located {
    async fn location(&self, _: Uuid) -> Result<Point, Error> {
        self.0.clone()
    }
}

struct SourceStub {
    answer: Result<Vec<Place>, Error>,
    calls: AtomicUsize,
    asked: Mutex<Option<(Category, Point)>>,
    gate: Semaphore,
}

impl SourceStub {
    fn answering(answer: Result<Vec<Place>, Error>) -> Arc<Self> {
        Arc::new(Self {
            answer,
            calls: AtomicUsize::new(0),
            asked: Mutex::new(None),
            gate: Semaphore::new(Semaphore::MAX_PERMITS),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl PlaceSource for SourceStub {
    async fn find(&self, category: Category, origin: Point) -> Result<Vec<Place>, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.asked.lock().unwrap() = Some((category, origin));
        drop(self.gate.acquire().await.unwrap());
        self.answer.clone()
    }
}

fn place_at(id: &str, latitude: f64, longitude: f64) -> Place {
    Place {
        id: id.to_owned(),
        name: id.to_owned(),
        latitude,
        longitude,
        ..Place::default()
    }
}

fn service(source: Arc<SourceStub>) -> NearbyService {
    NearbyService::new(Arc::new(Located(Ok(HOME))), source)
}

#[tokio::test]
async fn search_ranks_places_nearest_first_with_distances() {
    let source = SourceStub::answering(Ok(vec![
        place_at("far", 20.9, -156.45),
        place_at("near", 20.71, -156.45),
        place_at("middle", 20.78, -156.45),
    ]));
    let places = service(source)
        .search(Uuid::new_v4(), "drinks")
        .await
        .unwrap();
    let order: Vec<&str> = places.iter().map(|place| place.id.as_str()).collect();
    assert_eq!(order, ["near", "middle", "far"]);
    assert!(places[0].distance_km > 0.0 && places[0].distance_km < places[1].distance_km);
}

#[tokio::test]
async fn search_limits_the_number_of_places() {
    let found = (0..MAX_PLACES + 10)
        .map(|index| place_at(&index.to_string(), 20.7 + index as f64 / 1000.0, -156.45))
        .collect();
    let places = service(SourceStub::answering(Ok(found)))
        .search(Uuid::new_v4(), "drinks")
        .await
        .unwrap();
    assert_eq!(places.len(), MAX_PLACES);
}

#[tokio::test]
async fn search_asks_the_source_around_the_listing_location() {
    let source = SourceStub::answering(Ok(Vec::new()));
    service(source.clone())
        .search(Uuid::new_v4(), "coffee")
        .await
        .unwrap();
    let (asked, origin) = source.asked.lock().unwrap().unwrap();
    assert_eq!(asked.id, "coffee");
    assert_eq!(origin, HOME);
}

#[tokio::test]
async fn search_remembers_answers_per_listing_and_category() {
    let source = SourceStub::answering(Ok(vec![place_at("a", 20.71, -156.45)]));
    let service = service(source.clone());
    let listing = Uuid::new_v4();
    for _ in 0..3 {
        service.search(listing, "drinks").await.unwrap();
    }
    assert_eq!(source.calls(), 1);
    service.search(listing, "coffee").await.unwrap();
    service.search(Uuid::new_v4(), "drinks").await.unwrap();
    assert_eq!(source.calls(), 3);
}

#[tokio::test]
async fn search_asks_again_once_the_cache_has_expired() {
    let source = SourceStub::answering(Ok(Vec::new()));
    let start: DateTime<Utc> = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let clock = Arc::new(Mutex::new(start));
    let reading = clock.clone();
    let service =
        NearbyService::with_clock(Arc::new(Located(Ok(HOME))), source.clone(), move || {
            *reading.lock().unwrap()
        });
    let listing = Uuid::new_v4();
    service.search(listing, "drinks").await.unwrap();
    *clock.lock().unwrap() = start + (CACHE_LIFETIME - Duration::from_secs(60));
    service.search(listing, "drinks").await.unwrap();
    assert_eq!(source.calls(), 1);
    *clock.lock().unwrap() = start + (CACHE_LIFETIME + Duration::from_secs(60));
    service.search(listing, "drinks").await.unwrap();
    assert_eq!(source.calls(), 2);
}

#[tokio::test]
async fn search_does_not_remember_failures() {
    let failure = Error::SourceUnavailable("down".into());
    let source = SourceStub::answering(Err(failure.clone()));
    let service = service(source.clone());
    let listing = Uuid::new_v4();
    for _ in 0..2 {
        assert_eq!(
            service.search(listing, "drinks").await,
            Err(failure.clone())
        );
    }
    assert_eq!(source.calls(), 2);
}

#[tokio::test]
async fn search_rejects_an_unknown_category_without_calling_out() {
    let source = SourceStub::answering(Ok(Vec::new()));
    let found = service(source.clone())
        .search(Uuid::new_v4(), "'; drop table")
        .await;
    assert_eq!(found, Err(Error::UnknownCategory));
    assert_eq!(source.calls(), 0);
}

#[tokio::test]
async fn search_reports_a_missing_listing() {
    let source = SourceStub::answering(Ok(Vec::new()));
    let service = NearbyService::new(
        Arc::new(Located(Err(Error::ListingNotFound))),
        source.clone(),
    );
    assert_eq!(
        service.search(Uuid::new_v4(), "drinks").await,
        Err(Error::ListingNotFound)
    );
    assert_eq!(source.calls(), 0);
}

#[tokio::test]
async fn simultaneous_searches_share_one_upstream_call() {
    let source = Arc::new(SourceStub {
        answer: Ok(Vec::new()),
        calls: AtomicUsize::new(0),
        asked: Mutex::new(None),
        gate: Semaphore::new(0),
    });
    let service = Arc::new(service(source.clone()));
    let listing = Uuid::new_v4();
    let searches: Vec<_> = (0..8)
        .map(|_| {
            let service = service.clone();
            tokio::spawn(async move { service.search(listing, "drinks").await })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(50)).await;
    source.gate.add_permits(8);
    for search in searches {
        search.await.unwrap().unwrap();
    }
    assert_eq!(source.calls(), 1);
}

#[test]
fn every_advertised_category_exists() {
    for id in [
        "drinks",
        "liquor",
        "coffee",
        "food",
        "groceries",
        "pharmacy",
        "gas",
        "beaches",
        "shopping",
        "transit",
        "attractions",
    ] {
        let found = category(id).unwrap();
        assert_eq!(found.id, id);
        assert!(!found.keys.is_empty(), "{id}");
    }
}

#[test]
fn configuration_reads_the_api_key() {
    let config = GeoapifyConfig::from_lookup(|_| String::new());
    assert!(!config.configured());
    assert_eq!(config.base_url, "https://api.geoapify.com");
    assert_eq!(config.user_agent, "BetterGuests-Server/1.0");
    let config = GeoapifyConfig::from_lookup(|key| {
        assert_eq!(key, "GEOAPIFY_API_KEY");
        "  abc123  ".to_owned()
    });
    assert!(config.configured());
    assert_eq!(config.api_key, "abc123");
}

async fn geoapify_at(
    handler: impl Fn(Request) -> (StatusCode, String) + Clone + Send + Sync + 'static,
) -> GeoapifySource {
    let app = Router::new().fallback(move |request: Request| async move { handler(request) });
    source_at(serve_app(app).await, API_KEY)
}

async fn serve_app(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base_url
}

fn source_at(base_url: String, api_key: &str) -> GeoapifySource {
    GeoapifySource::new(GeoapifyConfig {
        base_url,
        api_key: api_key.to_owned(),
        user_agent: USER_AGENT.to_owned(),
    })
}

async fn geoapify_saying(body: &'static str) -> GeoapifySource {
    geoapify_at(move |_| (StatusCode::OK, body.to_owned())).await
}

#[tokio::test]
async fn geoapify_asks_for_named_places_in_a_circle_nearest_first() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let source = geoapify_at(move |request| {
        recorded.lock().unwrap().push((
            request.method().to_string(),
            request.uri().path().to_owned(),
            request.uri().query().unwrap_or_default().to_owned(),
            request.headers()["user-agent"].to_str().unwrap().to_owned(),
        ));
        (
            StatusCode::OK,
            r#"{"type":"FeatureCollection","features":[]}"#.to_owned(),
        )
    })
    .await;

    source.find(drinks(), HOME).await.unwrap();

    let (method, path, query, agent) = seen.lock().unwrap()[0].clone();
    assert_eq!((method.as_str(), path.as_str()), ("GET", "/v2/places"));
    assert_eq!(agent, USER_AGENT);
    let query = QueryValues::parse(&query);
    for (name, value) in [
        (
            "categories",
            "catering.bar,catering.pub,catering.biergarten,catering.taproom,adult.nightclub,production.brewery",
        ),
        ("filter", "circle:-156.45,20.7,8000"),
        ("bias", "proximity:-156.45,20.7"),
        ("conditions", "named"),
        ("limit", "20"),
        ("lang", "en"),
        ("apiKey", API_KEY),
    ] {
        assert_eq!(query.get(name), value, "{name}");
    }
}

#[tokio::test]
async fn geoapify_widens_the_circle_until_there_are_enough_places() {
    let radii = Arc::new(Mutex::new(Vec::new()));
    let recorded = radii.clone();
    let source = geoapify_at(move |request| {
        let filter = QueryValues::parse(request.uri().query().unwrap_or_default()).get("filter");
        let mut radii = recorded.lock().unwrap();
        radii.push(filter.rsplit(',').next().unwrap().to_owned());
        if radii.len() < 2 {
            return (StatusCode::OK, r#"{"features":[]}"#.to_owned());
        }
        let features: Vec<Value> = (1..=5)
            .map(|id| json!({"properties":{"place_id":id.to_string(),"name":"A","lat":1,"lon":1}}))
            .collect();
        (StatusCode::OK, json!({ "features": features }).to_string())
    })
    .await;

    let places = source.find(drinks(), HOME).await.unwrap();

    assert_eq!(places.len(), ENOUGH_PLACES);
    assert_eq!(*radii.lock().unwrap(), ["8000", "25000"]);
}

#[tokio::test]
async fn geoapify_keeps_what_it_found_when_a_wider_search_fails() {
    let calls = Arc::new(AtomicUsize::new(0));
    let source = geoapify_at(move |_| {
        if calls.fetch_add(1, Ordering::SeqCst) > 0 {
            return (StatusCode::BAD_GATEWAY, String::new());
        }
        (
            StatusCode::OK,
            r#"{"features":[{"properties":{"place_id":"1","name":"A","lat":1,"lon":1}}]}"#
                .to_owned(),
        )
    })
    .await;

    assert_eq!(source.find(drinks(), HOME).await.unwrap().len(), 1);
}

#[tokio::test]
async fn geoapify_maps_features_to_places() {
    let source = geoapify_saying(
        r#"{"type":"FeatureCollection","features":[
			{"type":"Feature","properties":{"place_id":"abc","name":"Tiki Bar","lat":20.71,"lon":-156.45,"street":"Kihei Road","city":"Kihei","categories":["catering","catering.bar"]},"geometry":{"type":"Point","coordinates":[-156.45,20.71]}},
			{"type":"Feature","properties":{"place_id":"def","name":"Fast Bite","categories":["catering","catering.fast_food"]},"geometry":{"type":"Point","coordinates":[-156.46,20.72]}},
			{"type":"Feature","properties":{"place_id":"ghi","name":"Mystery"},"geometry":{"type":"Point","coordinates":[-156.47,20.73]}}
		]}"#,
    )
    .await;

    let places = source.find(drinks(), HOME).await.unwrap();

    let expected = |id: &str, name: &str, detail: &str, latitude, longitude| Place {
        id: id.into(),
        name: name.into(),
        detail: detail.into(),
        latitude,
        longitude,
        distance_km: 0.0,
    };
    assert_eq!(
        places,
        [
            expected(
                "abc",
                "Tiki Bar",
                "Bar · Kihei Road · Kihei",
                20.71,
                -156.45
            ),
            expected("def", "Fast Bite", "Fast food", 20.72, -156.46),
            expected("ghi", "Mystery", "", 20.73, -156.47),
        ]
    );
}

#[tokio::test]
async fn geoapify_skips_features_without_a_name_an_id_or_a_position() {
    let source = geoapify_saying(
        r#"{"features":[
			{"properties":{"place_id":"a","lat":1,"lon":1}},
			{"properties":{"name":"No id","lat":1,"lon":1}},
			{"properties":{"place_id":"c","name":"Nowhere"}},
			{"properties":{"place_id":"d","name":"Fine","lat":1,"lon":2}}
		]}"#,
    )
    .await;

    let places = source.find(drinks(), HOME).await.unwrap();

    assert_eq!(places.len(), 1);
    assert_eq!(places[0].id, "d");
}

#[tokio::test]
async fn geoapify_failures_are_reported_as_unavailable_without_the_key() {
    for (name, status, body) in [
        ("bad key", StatusCode::UNAUTHORIZED, ""),
        ("over quota", StatusCode::TOO_MANY_REQUESTS, ""),
        ("server", StatusCode::BAD_GATEWAY, ""),
        ("garbled", StatusCode::OK, "<html>"),
    ] {
        let source = geoapify_at(move |_| (status, body.to_owned())).await;
        let error = source.find(drinks(), HOME).await.unwrap_err();
        assert!(
            matches!(error, Error::SourceUnavailable(_)),
            "{name}: {error}"
        );
        assert!(!error.to_string().contains(API_KEY), "{name}: {error}");
    }
}

#[tokio::test]
async fn an_unreachable_host_error_does_not_leak_the_api_key() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);

    let error = source_at(base_url, API_KEY)
        .find(drinks(), HOME)
        .await
        .unwrap_err();

    assert!(matches!(error, Error::SourceUnavailable(_)));
    assert!(!format!("{error} {error:?}").contains(API_KEY), "{error}");
}

#[tokio::test]
async fn geoapify_gives_up_on_a_slow_answer() {
    let app = Router::new().fallback(|| async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        "{}"
    });
    let mut source = source_at(serve_app(app).await, API_KEY);
    source.timeout = Duration::from_millis(100);

    let started = Instant::now();
    let found = source.find(drinks(), HOME).await;

    assert!(matches!(found, Err(Error::SourceUnavailable(_))));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn without_a_key_geoapify_is_never_called() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let base_url = serve_app(Router::new().fallback(move || async move {
        counted.fetch_add(1, Ordering::SeqCst);
    }))
    .await;

    let found = source_at(base_url, "").find(drinks(), HOME).await;

    assert_eq!(
        found,
        Err(Error::SourceUnavailable(
            "no geoapify api key configured".into()
        ))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn geoapify_accepts_numeric_names_and_other_text_fields() {
    let source = geoapify_saying(
        r#"{"features":[
			{"properties":{"place_id":"n","name":76,"street":12,"city":null,"lat":1,"lon":2,"categories":["service","service.vehicle.fuel"]}},
			{"properties":{"place_id":"o","name":{"en":"odd"},"lat":1,"lon":2}}
		]}"#,
    )
    .await;

    let places = source.find(category("gas").unwrap(), HOME).await.unwrap();

    assert_eq!(places.len(), 1);
    assert_eq!(places[0].name, "76");
    assert_eq!(places[0].detail, "Fuel · 12");
}

#[derive(Default)]
struct SearcherStub {
    answer: Option<Result<Vec<Place>, Error>>,
    asked: Mutex<Option<(Uuid, String)>>,
}

#[async_trait]
impl PlaceSearcher for SearcherStub {
    async fn search(&self, listing_id: Uuid, category_id: &str) -> Result<Vec<Place>, Error> {
        *self.asked.lock().unwrap() = Some((listing_id, category_id.to_owned()));
        self.answer.clone().unwrap_or_else(|| Ok(Vec::new()))
    }
}

async fn request(stub: Arc<SearcherStub>, target: &str) -> (Response, Value) {
    let searcher: Arc<dyn PlaceSearcher> = stub;
    let app = Router::new()
        .route("/api/v1/listings/{listing_id}/nearby", get(search))
        .with_state(searcher);
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri(target)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (
        parts.into_response(),
        serde_json::from_slice(&bytes).unwrap(),
    )
}

#[tokio::test]
async fn the_search_handler_returns_places_as_json() {
    let listing = Uuid::new_v4();
    let stub = Arc::new(SearcherStub {
        answer: Some(Ok(vec![Place {
            id: "N1".into(),
            name: "Tiki Bar".into(),
            detail: "Bar".into(),
            latitude: 20.71,
            longitude: -156.45,
            distance_km: 1.2,
        }])),
        ..SearcherStub::default()
    });

    let (response, body) = request(
        stub.clone(),
        &format!("/api/v1/listings/{listing}/nearby?category=drinks"),
    )
    .await;

    assert_eq!(response.headers()["cache-control"], "public, max-age=3600");
    assert_eq!(
        *stub.asked.lock().unwrap(),
        Some((listing, "drinks".to_owned()))
    );
    assert_eq!(
        body,
        json!({"category":"drinks","places":[{"id":"N1","name":"Tiki Bar","detail":"Bar","lat":20.71,"lon":-156.45,"distance_km":1.2}]})
    );
}

#[tokio::test]
async fn the_search_handler_returns_an_empty_list_not_null() {
    let (_, body) = request(
        Arc::default(),
        &format!("/api/v1/listings/{}/nearby?category=drinks", Uuid::new_v4()),
    )
    .await;
    assert_eq!(body["places"], json!([]));
}

#[tokio::test]
async fn the_search_handler_maps_failures_to_status_codes() {
    let listing = Uuid::new_v4();
    let valid = format!("/api/v1/listings/{listing}/nearby?category=drinks");
    for (target, error, status) in [
        (
            "/api/v1/listings/not-a-uuid/nearby?category=drinks".to_owned(),
            Error::Other("unused".into()),
            400,
        ),
        (valid.clone(), Error::UnknownCategory, 400),
        (valid.clone(), Error::ListingNotFound, 404),
        (valid.clone(), Error::SourceUnavailable("x".into()), 502),
        (valid.clone(), Error::Other("deadline".into()), 500),
    ] {
        let stub = Arc::new(SearcherStub {
            answer: Some(Err(error)),
            ..SearcherStub::default()
        });
        let (response, body) = request(stub, &target).await;
        assert_eq!(response.status(), status, "{target}");
        assert!(!body["error"].as_str().unwrap().is_empty());
        assert!(!response.headers().contains_key("cache-control"));
    }
}
