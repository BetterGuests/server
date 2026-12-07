use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
use http_body_util::BodyExt;
use tower::ServiceExt;
use uuid::Uuid;

use super::geoapify::places_from;
use super::*;
use crate::testing;

fn place(city: &str, region: &str, latitude: f64, longitude: f64, listings: i64) -> ListingPlace {
    ListingPlace {
        city: city.to_owned(),
        region: region.to_owned(),
        center: Point {
            latitude,
            longitude,
        },
        listings,
    }
}

fn live_places() -> Vec<ListingPlace> {
    vec![
        place("Bradenton", "Florida", 27.5, -82.6, 2),
        place("Gulf Breeze", "Florida", 30.38, -87.095, 2),
        place("Kihei", "Hawaii", 20.71, -156.44, 2),
        place("Cosby", "Tennessee", 35.8, -83.27, 1),
        place("Gatlinburg", "Tennessee", 35.77, -83.36, 1),
        place("Phoenix", "Arizona", 33.31, -111.99, 1),
        place("Pompano Beach", "Florida", 26.21, -80.13, 1),
        place("Sevier County", "Tennessee", 35.76, -83.66, 1),
        place("Sevierville", "Tennessee", 35.9, -83.63, 1),
        place("Southern Pines", "North Carolina", 35.21, -79.39, 1),
        place("Tulsa", "Oklahoma", 36.04, -95.9, 1),
    ]
}

const SMOKIES_TOWNS: [&str; 4] = ["Cosby", "Gatlinburg", "Sevier County", "Sevierville"];

#[derive(Default)]
struct PlacesStub {
    calls: AtomicUsize,
    broken: bool,
}

#[async_trait]
impl PlaceLister for PlacesStub {
    async fn listing_places(&self) -> Result<Vec<ListingPlace>, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.broken {
            return Err(Error::ListingPlaces("database is down".into()));
        }
        Ok(live_places())
    }
}

#[derive(Default)]
struct GeocoderStub {
    answers: HashMap<&'static str, Vec<GeocodedPlace>>,
    failure: Option<&'static str>,
    calls: AtomicUsize,
}

#[async_trait]
impl Geocoder for GeocoderStub {
    async fn geocode(&self, text: &str) -> Result<Vec<GeocodedPlace>, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match self.failure {
            Some(detail) => Err(Error::GeocoderUnavailable(detail.to_owned())),
            None => Ok(self.answers.get(text).cloned().unwrap_or_default()),
        }
    }
}

fn service_with(geocoder: Option<Arc<dyn Geocoder>>) -> DestinationService {
    let catalog = Arc::new(EmbeddedCatalog::new().unwrap());
    DestinationService::new(catalog, Arc::new(PlacesStub::default()), geocoder)
}

fn silent_geocoder() -> Option<Arc<dyn Geocoder>> {
    Some(Arc::new(GeocoderStub::default()))
}

fn towns_in(destination: &Destination) -> Vec<String> {
    live_places()
        .into_iter()
        .filter(|place| {
            let in_area = destination
                .area
                .is_some_and(|area| area.contains(place.center));
            let in_region = !destination.region.is_empty() && place.region == destination.region;
            in_area || in_region
        })
        .map(|place| place.city)
        .collect()
}

#[tokio::test]
async fn every_spelling_of_the_smokies_finds_the_smokies_homes() {
    let service = service_with(silent_geocoder());
    for text in [
        "Smoky Mountains",
        "Smokey Mountains",
        "  smokey   MOUNTAINS ",
        "Great Smoky Mountains",
        "Great Smoky Mountains National Park",
        "The Smokies",
        "smokies",
        "Smoky Mountain",
        "Smoky Mountians",
    ] {
        let destination = service.resolve(text).await.unwrap();
        assert_eq!(destination.id, "great-smoky-mountains", "{text}");
        assert_eq!(towns_in(&destination), SMOKIES_TOWNS, "{text}");
    }
}

#[tokio::test]
async fn towns_resolve_to_themselves_and_their_neighbours() {
    let service = service_with(silent_geocoder());
    type Case = (
        &'static str,
        &'static str,
        bool,
        &'static [&'static str],
        &'static [&'static str],
    );
    let cases: [Case; 3] = [
        (
            "Gatlinburg",
            "city:gatlinburg:tennessee",
            false,
            &["Gatlinburg", "Cosby", "Sevierville"],
            &["Southern Pines"],
        ),
        (
            "Gatlinberg",
            "city:gatlinburg:tennessee",
            true,
            &["Gatlinburg"],
            &[],
        ),
        (
            "Sevierville, TN",
            "city:sevierville:tennessee",
            false,
            &["Sevierville", "Sevier County"],
            &["Tulsa"],
        ),
    ];
    for (text, id, corrected, includes, excludes) in cases {
        let destination = service.resolve(text).await.unwrap();
        assert_eq!(destination.id, id, "{text}");
        assert_eq!(!destination.corrected.is_empty(), corrected, "{text}");
        let towns = towns_in(&destination);
        for town in includes {
            assert!(
                towns.iter().any(|found| found == town),
                "{text} misses {town}"
            );
        }
        for town in excludes {
            assert!(
                !towns.iter().any(|found| found == town),
                "{text} has {town}"
            );
        }
    }
    let unknown = service.resolve("pigeon forge").await;
    assert!(matches!(unknown, Err(Error::UnknownDestination)));
}

#[tokio::test]
async fn states_match_the_listings_own_state() {
    let service = service_with(silent_geocoder());
    for text in ["Tennessee", "tennesee", "TN"] {
        let destination = service.resolve(text).await.unwrap();
        assert_eq!(destination.kind, Kind::State, "{text}");
        assert_eq!(destination.region, "Tennessee", "{text}");
        assert!(destination.bounds.is_some(), "{text}");
        assert_eq!(towns_in(&destination), SMOKIES_TOWNS, "{text}");
    }
}

#[tokio::test]
async fn short_names_need_an_exact_match() {
    let service = service_with(None);
    assert_eq!(service.resolve("ohio").await.unwrap().region, "Ohio");
    assert!(
        matches!(
            service.resolve("zoin").await,
            Err(Error::UnknownDestination)
        ),
        "a four-letter typo must not be guessed"
    );
}

#[tokio::test]
async fn geocoder_streets_are_never_destinations() {
    let found = |name: &str, result_type: &str, latitude: f64, longitude: f64| GeocodedPlace {
        name: name.to_owned(),
        result_type: result_type.to_owned(),
        country: "US".to_owned(),
        center: Point {
            latitude,
            longitude,
        },
        ..GeocodedPlace::default()
    };
    let bounds = |west, south, east, north| {
        Some(Bounds {
            west,
            south,
            east,
            north,
        })
    };
    let geocoder = Arc::new(GeocoderStub {
        answers: HashMap::from([
            (
                "Bat Cave Road",
                vec![found("Bat Cave Road", "street", 35.92, -78.89)],
            ),
            (
                "Durham",
                vec![GeocodedPlace {
                    label: "Durham, NC, United States of America".to_owned(),
                    region: "North Carolina".to_owned(),
                    bounds: bounds(-79.0, 35.86, -78.75, 36.14),
                    ..found("Durham", "city", 35.996, -78.899)
                }],
            ),
            (
                "Southern Pines area",
                vec![GeocodedPlace {
                    bounds: bounds(-79.77, 35.04, -79.18, 35.58),
                    ..found("Moore County", "county", 35.31, -79.48)
                }],
            ),
        ]),
        ..GeocoderStub::default()
    });
    let service = service_with(Some(geocoder.clone()));
    assert!(matches!(
        service.resolve("Bat Cave Road").await,
        Err(Error::UnknownDestination)
    ));
    let durham = service.resolve("Durham").await.unwrap();
    assert_eq!(durham.kind, Kind::City);
    assert_eq!(durham.source, Source::Geocoder);
    assert_eq!(durham.id, "geo:city:35.9960,-78.8990");
    assert!(
        !towns_in(&durham).contains(&"Southern Pines".to_owned()),
        "Durham's area reaches Southern Pines, 75 km away"
    );
    let county = service.resolve("Southern Pines area").await.unwrap();
    assert_eq!(county.kind, Kind::County);
    assert!(towns_in(&county).contains(&"Southern Pines".to_owned()));
    service.resolve("Durham").await.unwrap();
    assert_eq!(
        geocoder.calls.load(Ordering::SeqCst),
        3,
        "a repeated lookup must come from the cache"
    );
}

fn broken_geocoder() -> Option<Arc<dyn Geocoder>> {
    Some(Arc::new(GeocoderStub {
        failure: Some("geoapify answered 503"),
        ..GeocoderStub::default()
    }))
}

#[tokio::test]
async fn geocoder_outage_is_reported_not_hidden() {
    let service = service_with(broken_geocoder());
    assert!(matches!(
        service.resolve("Asheville").await,
        Err(Error::GeocoderUnavailable(_))
    ));
    let smokies = service.resolve("Smokey Mountains").await.unwrap();
    assert_eq!(smokies.id, "great-smoky-mountains");
    assert!(matches!(
        service.resolve("   ").await,
        Err(Error::EmptyQuery)
    ));
}

#[tokio::test]
async fn suggestions_rank_places_with_homes() {
    let service = service_with(None);
    for (text, want) in [
        ("smo", "great-smoky-mountains"),
        ("smokey", "great-smoky-mountains"),
        ("the smok", "great-smoky-mountains"),
        ("gat", "city:gatlinburg:tennessee"),
        ("tenn", "state:tn"),
        ("sevierv", "city:sevierville:tennessee"),
        ("bradentin", "city:bradenton:florida"),
    ] {
        let suggestions = service.suggest(text).await.unwrap();
        assert_eq!(
            suggestions
                .first()
                .map(|first| first.destination.id.as_str()),
            Some(want),
            "{text}"
        );
    }
    assert_eq!(service.suggest("smoky").await.unwrap()[0].listings, 4);
    let ohio = service.suggest("ohi").await.unwrap();
    assert!(
        ohio.iter().all(|found| found.destination.id != "state:oh"),
        "a state with no homes is suggested"
    );
}

#[tokio::test]
async fn listing_places_are_cached_briefly() {
    let places = Arc::new(PlacesStub::default());
    let catalog = Arc::new(EmbeddedCatalog::new().unwrap());
    let service = DestinationService::new(catalog, places.clone(), None);
    for _ in 0..5 {
        service.suggest("gat").await.unwrap();
    }
    assert_eq!(places.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn normalizing_and_edit_distance() {
    assert_eq!(normalize("  The   Smokies!! "), "smokies");
    assert_eq!(normalize("Señor Café, TN"), "senor cafe tn");
    assert_eq!(normalize("The"), "the", "a lone 'the' must stay");
    for (first, second, want) in [
        ("smokey", "smoky", 1),
        ("mountians", "mountains", 1),
        ("gatlinberg", "gatlinburg", 1),
        ("zion", "ohio", 3),
    ] {
        assert_eq!(edit_distance(first, second), want, "{first} {second}");
    }
}

#[test]
fn catalog_entries_are_well_formed() {
    let catalog = EmbeddedCatalog::new().unwrap();
    let mut seen: HashMap<String, &str> = HashMap::new();
    for entry in catalog.entries() {
        assert!(
            !entry.osm.is_empty()
                && entry.margin_km > 0.0
                && entry.bounds.north - entry.bounds.south <= 5.0,
            "entry {} is missing its source or has an unlikely box",
            entry.id
        );
        for alias in &entry.aliases {
            let other = seen.insert(normalize(alias), &entry.id);
            assert!(other.is_none(), "alias {alias:?} belongs to {other:?} too");
        }
    }
}

fn geocoder_at(base_url: &str, api_key: &str) -> GeoapifyGeocoder {
    GeoapifyGeocoder::new(GeoapifyConfig {
        base_url: base_url.to_owned(),
        api_key: api_key.to_owned(),
        user_agent: "t".to_owned(),
    })
}

#[tokio::test]
async fn geocoder_refuses_any_host_but_geoapify() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = format!("http://{}", listener.local_addr().unwrap());
    let reached = Arc::new(AtomicUsize::new(0));
    let counter = reached.clone();
    let app = Router::new().fallback(move || async move {
        counter.fetch_add(1, Ordering::SeqCst);
        r#"{"results":[]}"#
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    for base_url in [local.as_str(), "http://api.geoapify.com"] {
        let refused = geocoder_at(base_url, "k").geocode("smoky mountains").await;
        assert!(
            matches!(refused, Err(Error::GeocoderUnavailable(_))),
            "{base_url}"
        );
    }
    assert_eq!(reached.load(Ordering::SeqCst), 0);
}

#[test]
fn geocoder_requests_and_answers_keep_their_shape() {
    let url = geocoder_at("https://api.geoapify.com/", "k y")
        .search_url("a&b=c d")
        .unwrap();
    assert_eq!(
        url.as_str(),
        "https://api.geoapify.com/v1/geocode/search?apiKey=k+y&filter=countrycode%3Aus&format=json&lang=en&limit=5&text=a%26b%3Dc+d"
    );
    let keyless = geocoder_at("https://api.geoapify.com", "").search_url("x");
    assert_eq!(
        keyless.unwrap_err().to_string(),
        "place lookup is unavailable: no geoapify api key configured"
    );
    let places = places_from(
        br#"{"results":[{"name":"Durham","formatted":"Durham, NC","state":null,"country_code":"us",
        "result_type":"city","lat":36,"lon":-78.9,"bbox":{"lon1":-78.7,"lat1":36.1,"lon2":-79,"lat2":35.8}},
        {"bbox":{"lon1":-500,"lat1":0,"lon2":0,"lat2":0}}]}"#,
    )
    .unwrap();
    assert_eq!(places[0].country, "US");
    assert_eq!(places[0].region, "");
    assert_eq!(
        places[0].bounds,
        Some(Bounds {
            west: -79.0,
            south: 35.8,
            east: -78.7,
            north: 36.1
        })
    );
    assert_eq!(places[1].bounds, None);
    assert!(places_from(br#"{"results":null}"#).unwrap().is_empty());
    assert!(places_from(b"not json").is_err());
}

async fn answer(service: DestinationService, uri: &str) -> (StatusCode, String, String) {
    let app = Router::new()
        .route("/suggest", get(suggest))
        .route("/resolve", get(resolve))
        .with_state(Arc::new(service));
    let response = app
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let cache = response.headers()[header::CACHE_CONTROL]
        .to_str()
        .unwrap()
        .to_owned();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, cache, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn handlers_answer_with_the_same_statuses_bodies_and_caching() {
    let found = answer(service_with(None), "/suggest?q=ohi").await;
    assert_eq!(
        found,
        (
            StatusCode::OK,
            "public, max-age=60".to_owned(),
            "{\"suggestions\":[]}\n".to_owned()
        )
    );
    let blank = answer(service_with(None), "/suggest").await;
    assert_eq!(blank.2, "{\"suggestions\":[]}\n");

    let (status, cache, body) = answer(service_with(None), "/resolve?q=Smokey+Mountains").await;
    assert_eq!(
        (status, cache.as_str()),
        (StatusCode::OK, "public, max-age=300")
    );
    assert!(body.starts_with(
        "{\"destination\":{\"id\":\"great-smoky-mountains\",\"name\":\"Great Smoky Mountains\",\
         \"label\":\"Great Smoky Mountains, Tennessee and North Carolina\",\
         \"kind\":\"national_park\",\"source\":\"catalog\",\"center\":{\"lat\":"
    ));
    assert!(!body.contains("region") && !body.contains("corrected_from"));

    let (_, _, state) = answer(service_with(None), "/resolve?q=Wyoming").await;
    assert_eq!(
        state,
        "{\"destination\":{\"id\":\"state:wy\",\"name\":\"Wyoming\",\
         \"label\":\"Wyoming, United States\",\"kind\":\"state\",\"source\":\"state\",\
         \"center\":{\"lat\":0,\"lon\":0},\"region\":\"Wyoming\"}}\n"
    );

    let (_, _, suggested) = answer(service_with(None), "/suggest?q=gat").await;
    assert!(suggested.contains("\"listing_count\":1}"));

    let long = format!("/resolve?q={}", "a".repeat(121));
    let unavailable_database = DestinationService::new(
        Arc::new(EmbeddedCatalog::new().unwrap()),
        Arc::new(PlacesStub {
            broken: true,
            ..PlacesStub::default()
        }),
        None,
    );
    let cases = [
        (
            answer(service_with(None), &long).await,
            StatusCode::BAD_REQUEST,
            "search is too long",
        ),
        (
            answer(service_with(None), "/resolve?q=%20").await,
            StatusCode::BAD_REQUEST,
            "type a place to search",
        ),
        (
            answer(service_with(None), "/resolve?q=zoin").await,
            StatusCode::NOT_FOUND,
            "we could not find that place",
        ),
        (
            answer(service_with(broken_geocoder()), "/resolve?q=Asheville").await,
            StatusCode::SERVICE_UNAVAILABLE,
            "place lookup is unavailable",
        ),
        (
            answer(unavailable_database, "/resolve?q=Asheville").await,
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not look up that place",
        ),
    ];
    for ((status, cache, body), want, message) in cases {
        assert_eq!(status, want, "{message}");
        assert_eq!(cache, "no-store");
        assert_eq!(body, format!("{{\"error\":\"{message}\"}}\n"));
    }
}

#[tokio::test]
async fn listing_places_come_from_published_listings() {
    let (Some(pool), Some(admin)) = (testing::pool().await, testing::superuser_pool().await) else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let city = testing::unique_street_code();
    for (latitude, status) in [
        (35.111, "published"),
        (35.121, "published"),
        (80.0, "draft"),
    ] {
        sqlx::query(
            "INSERT INTO app.listings (id, host_id, title, description, city, country_code, latitude, longitude, \
             listing_type, property_type, max_guests, minimum_age_to_book, bedrooms, beds, bathrooms, status, \
             created_at, updated_at) VALUES ($1, $2, 'Cabin in the woods', repeat('Quiet cabin. ', 10), $3, 'US', $4, -83.456, 'entire_place', \
             'cabin', 2, 18, 1, 1, 1, $5, now(), now())",
        )
        .bind(Uuid::new_v4())
        .bind(host)
        .bind(&city)
        .bind(latitude)
        .bind(status)
        .execute(&admin)
        .await
        .unwrap();
    }

    let places = PostgresDestinationStore::new(pool)
        .listing_places()
        .await
        .unwrap();
    sqlx::query("DELETE FROM app.listings WHERE host_id = $1")
        .bind(host)
        .execute(&admin)
        .await
        .unwrap();

    let found = places.iter().find(|place| place.city == city).unwrap();
    assert_eq!(found, &place(&city, "", 35.12, -83.46, 2));
}
