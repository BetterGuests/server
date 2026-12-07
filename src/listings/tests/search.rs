use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use serde_json::Value;

use super::super::*;
use super::stubs::lock;
use crate::destinations::{self, Bounds, Destination, Point, Resolver, Suggester, Suggestion};

#[derive(Default)]
struct SearcherStub {
    counts: SearchCounts,
    got: Mutex<Option<SearchFilter>>,
}

#[async_trait]
impl ListingSearcher for SearcherStub {
    async fn search(&self, filter: &SearchFilter) -> Result<SearchResult, Error> {
        *lock(&self.got) = Some(filter.clone());
        Ok(SearchResult {
            listings: Vec::new(),
            counts: self.counts,
        })
    }
}

#[derive(Default)]
struct ResolverStub {
    destination: Destination,
    failure: Option<fn() -> destinations::Error>,
    asked: Mutex<String>,
}

#[async_trait]
impl Resolver for ResolverStub {
    async fn resolve(&self, text: &str) -> Result<Destination, destinations::Error> {
        *lock(&self.asked) = text.to_owned();
        match self.failure {
            Some(failure) => Err(failure()),
            None => Ok(self.destination.clone()),
        }
    }
}

#[async_trait]
impl Suggester for ResolverStub {
    async fn suggest(&self, _: &str) -> Result<Vec<Suggestion>, destinations::Error> {
        Ok(vec![Suggestion {
            destination: Destination {
                id: "great-smoky-mountains".to_owned(),
                ..Destination::default()
            },
            listings: 4,
        }])
    }
}

async fn run_search(
    searcher: &Arc<SearcherStub>,
    resolver: &Arc<ResolverStub>,
    query: &str,
) -> (StatusCode, Value) {
    let api = Arc::new(ListingApi::new().with_search(
        searcher.clone(),
        resolver.clone(),
        resolver.clone(),
    ));
    let response = search(State(api), RawQuery(Some(query.to_owned()))).await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn counts(in_area: i64, fit_guests: i64, matching: i64) -> SearchCounts {
    SearchCounts {
        in_area,
        fit_guests,
        matching,
    }
}

#[tokio::test]
async fn search_says_why_nothing_came_back() {
    let smokies = Destination {
        id: "great-smoky-mountains".to_owned(),
        center: Point {
            latitude: 35.63,
            longitude: -83.5,
        },
        area: Some(Bounds {
            west: -84.2,
            south: 35.2,
            east: -82.8,
            north: 36.0,
        }),
        ..Destination::default()
    };
    let unknown: fn() -> destinations::Error = || destinations::Error::UnknownDestination;
    let down: fn() -> destinations::Error =
        || destinations::Error::GeocoderUnavailable(String::new());
    for (found, failure, expected) in [
        (counts(4, 4, 4), None, "ok"),
        (counts(0, 0, 0), None, "no_listings_in_area"),
        (counts(4, 0, 0), None, "too_many_guests"),
        (counts(4, 4, 0), None, "unavailable_for_dates"),
        (counts(0, 0, 0), Some(unknown), "unknown_destination"),
        (counts(0, 0, 0), Some(down), "geocoder_unavailable"),
    ] {
        let searcher = Arc::new(SearcherStub {
            counts: found,
            ..SearcherStub::default()
        });
        let resolver = Arc::new(ResolverStub {
            destination: smokies.clone(),
            failure,
            ..ResolverStub::default()
        });
        let (status, body) = run_search(
            &searcher,
            &resolver,
            "q=Smokey+Mountains&guests=2&check_in=2027-01-08&check_out=2027-01-10",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], expected);
        if failure.is_none() {
            let filter = lock(&searcher.got).clone().expect("searched");
            assert_eq!(filter.area.map(|area| area.north), Some(36.0));
            assert_eq!(filter.guests, 2);
            assert!(filter.check_in.is_some());
        }
        if expected == "unknown_destination" {
            assert!(
                body["suggestions"]
                    .as_array()
                    .is_some_and(|list| !list.is_empty())
            );
            assert_eq!(body["destination"], Value::Null);
            assert_eq!(body["listings"], serde_json::json!([]));
        }
    }
}

#[tokio::test]
async fn searching_this_area_uses_the_map_box_instead_of_the_destination() {
    let searcher = Arc::new(SearcherStub {
        counts: counts(1, 1, 1),
        ..SearcherStub::default()
    });
    let resolver = Arc::new(ResolverStub::default());
    let (status, body) = run_search(
        &searcher,
        &resolver,
        "q=Smokey+Mountains&bbox=-83.7,35.6,-83.2,35.95",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["destination"], Value::Null);
    assert!(lock(&resolver.asked).is_empty());
    let filter = lock(&searcher.got).clone().expect("searched");
    let area = filter.area.expect("area");
    assert_eq!((area.west, area.north), (-83.7, 35.95));
    assert!(filter.center.is_some());
}

#[tokio::test]
async fn search_rejects_bad_input() {
    let searcher = Arc::new(SearcherStub::default());
    let resolver = Arc::new(ResolverStub::default());
    for query in [
        "bbox=1,2,3",
        "bbox=-80,40,-90,30",
        "bbox=a,b,c,d",
        "bbox=-200,0,0,10",
        "guests=0",
        "guests=999",
        "check_in=2027-01-08",
        "check_in=2027-01-10&check_out=2027-01-08",
        "check_in=01/08/2027&check_out=01/10/2027",
    ] {
        let (status, _) = run_search(&searcher, &resolver, query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    }
}
