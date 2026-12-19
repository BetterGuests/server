use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::header;

use super::super::client::{
    FlexibleNumber, Payload, decode_payload, get_json, new_api_client, sensible_nightly_cents,
};
use super::super::countries::country_code;
use super::super::guesty::GuestyPage;
use super::super::hostaway::{HostawayListing, street_from};
use super::super::lodgify::{LodgifyRoom, add_rooms};
use super::super::ownerrez::OwnerRezProperty;
use super::*;

#[tokio::test]
async fn hostaway_listings_are_read_with_photos_in_their_sort_order() {
    let (address, log) = api_answering(&[
        ("/v1/accessTokens", r#"{"token_type":"Bearer","expires_in":100,"access_token":"t"}"#),
        ("/v1/propertyTypes", r#"{"status":"success","result":[{"id":1,"name":"Apartment"}]}"#),
        (
            "/v1/listings",
            r#"{"status":"success","result":[{"id":42,"name":"internal","externalListingName":"Harbour flat","description":"Two rooms above the harbour.",
            "street":"2 Quay","city":"Portland","state":"ME","zipcode":"04101","countryCode":"US","lat":43.6,"lng":"-70.2","propertyTypeId":1,"roomType":"entire_home",
            "personCapacity":4,"bedroomsNumber":2,"bedsNumber":2,"bathroomsNumber":1,"price":149.5,"currencyCode":"USD",
            "listingImages":[{"url":"https://img/2","sortOrder":2},{"url":"https://img/1","sortOrder":1}]}]}"#,
        ),
    ])
    .await;
    let source = HostawaySource::new()
        .with_base_url(address)
        .with_token_settle_time(Duration::ZERO);

    let properties = source.properties(&account("1", "k"), soon()).await.unwrap();

    assert_eq!(properties.len(), 1);
    let got = &properties[0];
    assert_eq!(got.id, "42");
    assert_eq!(got.title, "Harbour flat");
    assert_eq!(got.property_type, PropertyType::APARTMENT);
    assert_eq!(got.nightly_cents, 14950);
    assert_eq!(got.address.longitude, -70.2);
    assert_eq!(got.photo_urls[0], "https://img/1");
    let log = log.lock().unwrap();
    assert_eq!(
        log[0].header("content-type"),
        "application/x-www-form-urlencoded"
    );
    assert_eq!(
        log[0].body,
        "client_id=1&client_secret=k&grant_type=client_credentials&scope=general"
    );
    assert_eq!(
        log[1].query,
        "includeResources=1&specialStatus%5B%5D=active&limit=100&offset=0"
    );
    assert_eq!(log[1].header("authorization"), "Bearer t");
}

#[tokio::test]
async fn guesty_reuses_its_token_because_only_five_are_allowed_a_day() {
    let (address, log) = api_answering(&[
        ("/oauth2/token", r#"{"token_type":"Bearer","expires_in":86400,"access_token":"t"}"#),
        (
            "/v1/listings",
            r#"{"results":[{"_id":"a","title":"Loft","publicDescription":{"summary":"Bright loft by the station."},
            "address":{"street":"5 Rail St","city":"Leeds","country":"United Kingdom","lat":53.8,"lng":-1.5},
            "propertyType":"Loft","roomType":"Entire home/apt","accommodates":2,"bedrooms":1,"prices":{"basePrice":90,"currency":"GBP"},
            "pictures":[{"original":"https://img/o","large":"https://img/l"}]}]}"#,
        ),
        (
            "/v1/properties/spaces/unit-type/a",
            r#"{"spaces":[{"type":"BEDROOM","beds":{"QUEEN_BED":1,"SOFA_BED":1}}],"bathrooms":{"PRIVATE":1}}"#,
        ),
    ])
    .await;
    let source = GuestySource::new().with_base_url(address);
    let credentials = account("id", "secret");

    for _ in 0..2 {
        let properties = source.properties(&credentials, soon()).await.unwrap();
        assert_eq!(properties[0].beds, 2);
        assert_eq!(properties[0].bathrooms, 1.0);
        assert_eq!(properties[0].address.country_code, "GB");
        assert_eq!(properties[0].photo_urls[0], "https://img/l");
    }

    let log = log.lock().unwrap();
    let tokens: Vec<_> = log
        .iter()
        .filter(|seen| seen.method == "POST" && seen.path == "/oauth2/token")
        .collect();
    assert_eq!(tokens.len(), 1);
    assert_eq!(
        tokens[0].body,
        "client_id=id&client_secret=secret&grant_type=client_credentials&scope=open-api"
    );
    assert_eq!(
        log[1].query,
        "fields=_id+title+nickname+publicDescription+address+propertyType+roomType+accommodates+bedrooms+beds+bathrooms+prices+pictures&limit=100&skip=0"
    );
}

#[test]
fn guesty_accepts_a_bare_array_of_listings() {
    let page: GuestyPage = decode_payload(br#"[{"_id":"a"}]"#).unwrap();
    assert_eq!(page.0.len(), 1);
}

#[tokio::test]
async fn lodgify_room_details_fill_a_single_unit_property() {
    let (address, log) = api_answering(&[
        (
            "/v2/properties",
            r#"{"items":[{"id":7,"name":"Dune house","city":"Cannon Beach","country_code":"us","image_url":"//cdn/a.jpg"}]}"#,
        ),
        (
            "/v2/properties/7/rooms",
            r#"[{"max_people":6,"bedrooms":3,"bathrooms":2,"images":[{"url":"//cdn/a.jpg"},{"url":"//cdn/b.jpg"}]}]"#,
        ),
    ])
    .await;
    let source = LodgifySource::new().with_base_url(address);

    let properties = source.properties(&secret("k"), soon()).await.unwrap();

    assert_eq!(properties[0].max_guests, 6);
    assert_eq!(properties[0].photo_urls.len(), 2);
    assert_eq!(properties[0].photo_urls[1], "https://cdn/b.jpg");
    let log = log.lock().unwrap();
    assert_eq!(log[0].query, "page=1&size=50&includeInOut=false");
    assert_eq!(log[0].header("x-apikey"), "k");
}

#[test]
fn several_lodgify_room_types_are_not_added_up_into_one_home() {
    let mut property = Property::default();
    let rooms: Vec<LodgifyRoom> =
        decode_payload(br#"[{"max_people":2},{"max_people":4}]"#).unwrap();
    add_rooms(&mut property, &rooms);
    assert_eq!(property.max_guests, 0);
}

#[tokio::test]
async fn a_refused_key_is_reported_as_refused() {
    let (address, _) = serve(|_| StatusCode::UNAUTHORIZED.into_response()).await;
    let source = LodgifySource::new().with_base_url(address);

    let refused = source.properties(&secret("wrong"), soon()).await;

    assert!(matches!(refused, Err(Error::CredentialsRefused)));
}

#[tokio::test]
async fn an_api_key_is_never_carried_along_a_redirect() {
    let (elsewhere, followed) = api_answering(&[]).await;
    let (address, _) = serve(move |_| {
        (StatusCode::FOUND, [(header::LOCATION, elsewhere.clone())]).into_response()
    })
    .await;
    let source = LodgifySource::new().with_base_url(address);

    let failed = source.properties(&secret("k"), soon()).await;

    assert!(matches!(failed, Err(Error::ProviderFailed(_))));
    assert!(followed.lock().unwrap().is_empty());
}

#[test]
fn country_names_become_two_letter_codes() {
    for (given, want) in [
        ("United States", "US"),
        ("usa", "US"),
        ("Israel", "IL"),
        ("uk", "GB"),
        ("de", "DE"),
        ("Narnia", ""),
    ] {
        assert_eq!(country_code(given), want, "{given}");
    }
}

#[tokio::test]
async fn archived_hostaway_listings_are_not_asked_for() {
    let (address, log) = serve(|_| r#"{"access_token":"t","result":[]}"#.into_response()).await;
    let source = HostawaySource::new()
        .with_base_url(address)
        .with_token_settle_time(Duration::ZERO);

    source.properties(&account("1", "k"), soon()).await.unwrap();

    let log = log.lock().unwrap();
    let listed = log.iter().find(|seen| seen.path == "/v1/listings").unwrap();
    assert!(listed.query.contains("specialStatus%5B%5D=active"));
}

#[test]
fn hostaway_fills_beds_street_and_description_from_its_other_fields() {
    let listing: HostawayListing = serde_json::from_str(
        r#"{"airbnbSummary":"Cozy flat near the centre.","city":"Bremerhaven",
        "address":"Schulstrasse 7, Bremerhaven, Bremen 27570, Germany",
        "listingBedTypes":[{"quantity":1},{"quantity":2}]}"#,
    )
    .unwrap();

    let got = listing.property(&HashMap::new());

    assert_eq!(got.beds, 3);
    assert_eq!(got.address.line1, "Schulstrasse 7");
    assert_eq!(got.description, "Cozy flat near the centre.");
}

#[test]
fn a_city_alone_is_not_taken_as_a_street() {
    for address in ["", "Bremerhaven", "Bremerhaven, Germany"] {
        assert_eq!(street_from(address, "Bremerhaven"), "", "{address}");
    }
}

#[tokio::test]
async fn inactive_lodgify_properties_are_left_out() {
    let (address, _) = api_answering(&[
        (
            "/v2/properties",
            r#"{"items":[{"id":1,"name":"Closed","is_active":false},{"id":2,"name":"Open","is_active":true}]}"#,
        ),
        (
            "/v2/properties/2/rooms",
            r#"[{"description":"A quiet room by the sea.","image_url":"//cdn/room.jpg"}]"#,
        ),
    ])
    .await;
    let source = LodgifySource::new().with_base_url(address);

    let properties = source.properties(&secret("k"), soon()).await.unwrap();

    assert_eq!(properties.len(), 1);
    assert_eq!(properties[0].id, "2");
    assert_eq!(properties[0].description, "A quiet room by the sea.");
    assert_eq!(properties[0].photo_urls.len(), 1);
}

#[test]
fn a_guesty_numeric_zip_code_and_foreign_price_are_read() {
    let page: GuestyPage = decode_payload(
        br#"[{"_id":"a","address":{"zipcode":11102},"prices":{"basePrice":90,"currency":"GBP","basePriceUSD":120}}]"#,
    )
    .unwrap();

    let got = page.0.into_iter().next().unwrap().property();

    assert_eq!(got.address.postal_code, "11102");
    assert_eq!(got.nightly_cents, 12000);
    assert_eq!(got.currency, "USD");
}

#[tokio::test]
async fn a_refused_guesty_token_is_not_kept() {
    let (address, _) = serve(|seen| match seen.path.as_str() {
        "/oauth2/token" => r#"{"access_token":"t","expires_in":86400}"#.into_response(),
        _ => StatusCode::UNAUTHORIZED.into_response(),
    })
    .await;
    let source = GuestySource::new().with_base_url(address);

    let refused = source.properties(&account("id", "secret"), soon()).await;

    assert!(matches!(refused, Err(Error::CredentialsRefused)));
    assert_eq!(source.cached_tokens().await, 0);
}

#[derive(Default, serde::Deserialize)]
struct Anything {}

impl Payload for Anything {}

#[tokio::test]
async fn a_short_rate_limit_is_waited_out_once() {
    for (given, want) in [("0", 2), ("600", 1), ("", 1)] {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let (address, _) = serve(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, given)],
            )
                .into_response()
        })
        .await;

        let busy = get_json::<Anything>(&new_api_client(), &address, &[], soon()).await;

        assert!(matches!(busy, Err(Error::ProviderBusy)));
        assert_eq!(calls.load(Ordering::SeqCst), want, "retry after {given:?}");
    }
}

#[test]
fn ownerrez_counts_a_half_bath_as_half() {
    let entry: OwnerRezProperty =
        serde_json::from_str(r#"{"bathrooms":3,"bathrooms_full":2,"bathrooms_half":1}"#).unwrap();
    assert_eq!(entry.property().bathrooms, 2.5);
}

#[tokio::test]
async fn a_busy_system_is_reported_instead_of_importing_half_a_place() {
    let (address, _) = serve(|seen| match seen.path.as_str() {
        "/v2/properties" => r#"{"items":[{"id":1,"name":"Flat"}]}"#.into_response(),
        _ => StatusCode::TOO_MANY_REQUESTS.into_response(),
    })
    .await;
    let lodgify: Box<dyn Source> = Box::new(LodgifySource::new().with_base_url(&address));
    let ownerrez: Box<dyn Source> =
        Box::new(OwnerRezSource::new("c_1", "s", "https://web/back").with_base_url(&address));

    for (name, source) in [("lodgify", lodgify), ("ownerrez", ownerrez)] {
        let busy = source.properties(&secret("k"), soon()).await;
        assert!(matches!(busy, Err(Error::ProviderBusy)), "{name}");
    }
}

#[tokio::test]
async fn responses_are_read_leniently_where_the_previous_server_was() {
    let (address, _) = api_answering(&[
        (
            "/v2/properties",
            r#"{"items":[{"id":1,"name":null,"latitude":"north","longitude":null,"extra":1}]} trailing"#,
        ),
        ("/v2/properties/1/rooms", "null"),
    ])
    .await;
    let source = LodgifySource::new().with_base_url(address);

    let properties = source.properties(&secret("k"), soon()).await.unwrap();

    assert_eq!(properties[0].title, "");
    assert_eq!(properties[0].address.latitude, 0.0);

    let (address, _) = api_answering(&[("/v2/properties", "[]")]).await;
    let source = LodgifySource::new().with_base_url(address);
    let failed = source.properties(&secret("k"), soon()).await;
    assert!(matches!(failed, Err(Error::ProviderFailed(_))));
}

#[tokio::test]
async fn a_compressed_answer_is_read() {
    let (address, log) = serve(|_| {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut encoder, br#"{"items":[]}"#).unwrap();
        (
            [(header::CONTENT_ENCODING, "gzip")],
            encoder.finish().unwrap(),
        )
            .into_response()
    })
    .await;
    let source = LodgifySource::new().with_base_url(address);

    let properties = source.properties(&secret("k"), soon()).await.unwrap();

    assert!(properties.is_empty());
    assert_eq!(log.lock().unwrap()[0].header("accept-encoding"), "gzip");
}

#[tokio::test]
async fn paging_stops_at_one_hundred_places() {
    let (address, log) = serve(|seen| {
        if seen.path != "/v2/properties" {
            return StatusCode::NOT_FOUND.into_response();
        }
        let items = vec![r#"{"id":1}"#; 50].join(",");
        format!(r#"{{"items":[{items}]}}"#).into_response()
    })
    .await;
    let source = LodgifySource::new().with_base_url(address);

    let properties = source.properties(&secret("k"), soon()).await.unwrap();

    assert_eq!(properties.len(), 100);
    let pages = log
        .lock()
        .unwrap()
        .iter()
        .filter(|seen| seen.path == "/v2/properties")
        .count();
    assert_eq!(pages, 2);
}

#[tokio::test]
async fn ownerrez_follows_only_relative_next_pages_up_to_ten() {
    let (address, log) = serve(|seen| match seen.path.as_str() {
        "/v2/properties" => {
            r#"{"items":[],"next_page_url":"/v2/properties?limit=100&offset=1"}"#.into_response()
        }
        _ => r#"{"items":[],"next_page_url":"https://elsewhere.test/v2/listings"}"#.into_response(),
    })
    .await;
    let source = OwnerRezSource::new("c_1", "s", "https://web/back").with_base_url(address);

    source.properties(&secret("k"), soon()).await.unwrap();

    assert_eq!(log.lock().unwrap().len(), 11);
}

#[tokio::test]
async fn a_slow_guesty_sign_in_does_not_hold_up_another_host() {
    let router = axum::Router::new().fallback(|body: String| async move {
        if body.contains("client_id=slow") {
            std::future::pending::<()>().await;
        }
        r#"{"token_type":"Bearer","expires_in":86400,"access_token":"t","results":[]}"#
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let source = std::sync::Arc::new(GuestySource::new().with_base_url(address));
    let stuck = tokio::spawn({
        let source = source.clone();
        async move { source.properties(&account("slow", "secret"), soon()).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let other = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        source.properties(&account("quick", "secret"), soon()),
    )
    .await;

    stuck.abort();
    assert!(other.expect("waited behind another sign-in").is_ok());
}

#[test]
fn hospitable_prices_in_cents_are_kept_only_when_they_are_sensible() {
    assert_eq!(sensible_nightly_cents(FlexibleNumber(12900.0)), 12900);
    assert_eq!(sensible_nightly_cents(FlexibleNumber(12899.6)), 12900);
    assert_eq!(
        sensible_nightly_cents(FlexibleNumber(10_000_000.0)),
        10_000_000
    );
    for refused in [0.0, -500.0, 10_000_001.0, f64::NAN, f64::INFINITY] {
        assert_eq!(
            sensible_nightly_cents(FlexibleNumber(refused)),
            0,
            "{refused}"
        );
    }
}
