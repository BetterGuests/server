use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use uuid::Uuid;

use super::super::featured::{
    DEFAULT_FEATURED_LIMIT, MAX_FEATURED_LIMIT, clamp_featured_limit, order_by_boost,
    promote_sponsored,
};
use super::super::house_rules::{RULE_KEYS_BY_TITLE, validate_rules};
use super::super::purge::PURGE_BATCH;
use super::super::store::top_percent;
use super::super::*;
use super::stubs::*;

#[tokio::test]
async fn create_listing_blocks_contact_details_in_guest_facing_text() {
    let changes: [fn(&mut CreateListingInput); 3] = [
        |input| input.title = "Cabin 865-555-1234".to_owned(),
        |input| input.description = "A quiet house. Book at www.mycabin.com".to_owned(),
        |input| input.address.line2 = "Venmo only".to_owned(),
    ];
    for change in changes {
        let mut input = valid_create_input();
        change(&mut input);
        let error = service_without_media()
            .create_listing(Uuid::new_v4(), input)
            .await
            .expect_err("contact details");
        assert!(matches!(error, Error::ListingContact), "{error}");
        assert!(error.is_invalid_listing());
    }
}

fn listing_at(title: &str, tier: i64) -> PublicListing {
    PublicListing {
        title: title.to_owned(),
        boost_tier: tier,
        sponsored: tier > 0,
        ..PublicListing::default()
    }
}

fn titles(listings: &[PublicListing]) -> Vec<&str> {
    listings
        .iter()
        .map(|listing| listing.title.as_str())
        .collect()
}

#[test]
fn promoting_sponsored_leads_with_the_highest_tiers_up_to_the_limit() {
    let mut results = vec![
        listing_at("near", 0),
        listing_at("spot-a", 1),
        listing_at("far", 0),
        listing_at("premier", 3),
        listing_at("spot-b", 1),
        listing_at("featured", 2),
        listing_at("spot-c", 1),
    ];
    promote_sponsored(&mut results, 3);
    assert_eq!(
        titles(&results),
        [
            "premier", "featured", "spot-a", "near", "far", "spot-b", "spot-c"
        ]
    );
}

#[test]
fn promoting_sponsored_leaves_unboosted_results_alone() {
    let mut results = vec![listing_at("a", 0), listing_at("b", 0), listing_at("c", 0)];
    promote_sponsored(&mut results, 3);
    assert_eq!(titles(&results), ["a", "b", "c"]);
}

#[test]
fn ordering_by_boost_keeps_organic_order_within_a_tier() {
    let mut results = vec![
        listing_at("a", 0),
        listing_at("b", 2),
        listing_at("c", 0),
        listing_at("d", 2),
    ];
    order_by_boost(&mut results);
    assert_eq!(titles(&results), ["b", "d", "a", "c"]);
}

#[test]
fn placements_need_the_right_tier() {
    for (placement, tier) in [
        (PLACEMENT_SEARCH, 1),
        (PLACEMENT_MAP, 1),
        (PLACEMENT_HOME, 2),
        (PLACEMENT_SAVED, 3),
    ] {
        assert_eq!(placement_min_tier(placement), Some(tier), "{placement}");
    }
    assert_eq!(placement_min_tier("footer"), None);
}

#[test]
fn the_featured_limit_is_bounded() {
    for (asked, given) in [
        (0, DEFAULT_FEATURED_LIMIT),
        (-4, DEFAULT_FEATURED_LIMIT),
        (5, 5),
        (500, MAX_FEATURED_LIMIT),
    ] {
        assert_eq!(clamp_featured_limit(asked), given, "{asked}");
    }
}

fn rules(titles: &[&str]) -> Vec<HouseRule> {
    titles
        .iter()
        .map(|title| HouseRule {
            title: (*title).to_owned(),
            description: String::new(),
        })
        .collect()
}

#[test]
fn hosts_may_pick_listed_rules_and_times() {
    let mut picked = rules(&[
        " Quiet hours: 10:00 PM to 8:00 AM ",
        "Pets allowed",
        "Parking: up to 2 cars",
    ]);
    validate_rules(&mut picked).expect("listed rules");
    assert_eq!(picked[0].title, "Quiet hours: 10:00 PM to 8:00 AM");
}

#[test]
fn hosts_cannot_ask_for_more_than_the_list_allows() {
    let mut detailed = rules(&["No smoking indoors"]);
    detailed[0].description = "Or a $500 fee".to_owned();
    for mut refused in [
        rules(&["Mop every floor"]),
        rules(&["Quiet hours: 6:00 PM to 8:00 AM"]),
        rules(&["Quiet hours: 10:00 PM to 11:00 AM"]),
        rules(&["Parking: up to 7 cars"]),
        detailed,
        rules(&["No fireworks", "No fireworks"]),
        rules(&["No smoking indoors", "No smoking anywhere on the property"]),
        rules(&["  "]),
        rules(&["Parking: up to {0}"]),
    ] {
        let outcome = validate_rules(&mut refused);
        assert!(
            outcome.is_err_and(|error| error.is_invalid_listing()),
            "{refused:?}"
        );
    }
}

#[test]
fn every_listed_choice_can_be_saved() {
    for title in RULE_KEYS_BY_TITLE.keys() {
        validate_rules(&mut rules(&[title])).expect(title);
    }
}

#[derive(Default)]
struct PurgeStoreStub {
    results: Mutex<Vec<i64>>,
    calls: Mutex<usize>,
}

#[async_trait]
impl ListingPurgeStore for PurgeStoreStub {
    async fn purge_archived(&self, _: i64, _: i64) -> Result<i64, Error> {
        *lock(&self.calls) += 1;
        Ok(lock(&self.results).remove(0))
    }
}

#[test]
fn the_purge_wait_defaults_to_half_a_year_and_cannot_be_too_short() {
    assert_eq!(purge_days_from(|_| String::new()), Ok(180));
    assert_eq!(purge_days_from(|_| " 90 ".to_owned()), Ok(90));
    for value in ["29", "0", "-5", "soon", "1.5"] {
        assert_eq!(
            purge_days_from(|_| value.to_owned()),
            Err("LISTING_PURGE_DAYS must be a whole number of days, at least 30".to_owned()),
            "{value}"
        );
    }
}

#[tokio::test]
async fn the_purge_keeps_going_only_while_batches_are_full() {
    for (results, total, calls) in [
        (vec![PURGE_BATCH, PURGE_BATCH, 3], PURGE_BATCH * 2 + 3, 3),
        (vec![2], 2, 1),
    ] {
        let store = Arc::new(PurgeStoreStub {
            results: Mutex::new(results),
            ..PurgeStoreStub::default()
        });
        let (purged, outcome) = PurgeJob::new(store.clone(), 180).run_once().await;
        outcome.expect("purge");
        assert_eq!((purged, *lock(&store.calls)), (total, calls));
    }
}

#[test]
fn top_percent_needs_enough_rated_listings_and_a_high_rank() {
    for (rated, at_least, expected) in [
        (20, 1, 5),
        (20, 2, 10),
        (20, 3, 0),
        (19, 1, 0),
        (40, 0, 0),
        (30, 1, 4),
        (40, 20, 0),
    ] {
        assert_eq!(top_percent(rated, at_least), expected, "{rated} {at_least}");
    }
}

struct ZoneStub(Option<&'static str>);

impl TimeZoneFinder for ZoneStub {
    fn zone_at(&self, _: f64, _: f64) -> Option<String> {
        self.0.map(str::to_owned)
    }
}

#[tokio::test]
async fn create_listing_sets_the_time_zone_from_the_address() {
    for (finder, expected) in [
        (
            Some(ZoneStub(Some("America/Los_Angeles"))),
            "America/Los_Angeles",
        ),
        (Some(ZoneStub(None)), "America/New_York"),
        (None, "America/New_York"),
    ] {
        let mut service = service_without_media();
        if let Some(finder) = finder {
            service = service.with_time_zones(Arc::new(finder));
        }
        let listing = service
            .create_listing(Uuid::new_v4(), valid_create_input())
            .await
            .expect("create");
        assert_eq!(listing.time_zone, expected);
    }
}
