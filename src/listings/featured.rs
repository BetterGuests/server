use super::PublicListing;

pub const PLACEMENT_SEARCH: &str = "search";
pub const PLACEMENT_MAP: &str = "map";
pub const PLACEMENT_HOME: &str = "home";
pub const PLACEMENT_SAVED: &str = "saved";

pub(super) const DEFAULT_FEATURED_LIMIT: i64 = 8;
pub(super) const MAX_FEATURED_LIMIT: i64 = 12;
pub(super) const SEARCH_SPONSORED_LEAD: usize = 3;

pub fn placement_min_tier(placement: &str) -> Option<i64> {
    match placement {
        PLACEMENT_SEARCH | PLACEMENT_MAP => Some(1),
        PLACEMENT_HOME => Some(2),
        PLACEMENT_SAVED => Some(3),
        _ => None,
    }
}

pub(super) fn clamp_featured_limit(limit: i64) -> i64 {
    if limit < 1 {
        DEFAULT_FEATURED_LIMIT
    } else {
        limit.min(MAX_FEATURED_LIMIT)
    }
}

pub(super) fn order_by_boost(listings: &mut [PublicListing]) {
    listings.sort_by_key(|listing| std::cmp::Reverse(listing.boost_tier));
}

pub(super) fn promote_sponsored(listings: &mut Vec<PublicListing>, lead: usize) {
    let mut sponsored: Vec<usize> = (0..listings.len())
        .filter(|index| listings[*index].boost_tier > 0)
        .collect();
    sponsored.sort_by_key(|index| std::cmp::Reverse(listings[*index].boost_tier));
    sponsored.truncate(lead);
    let mut remaining: Vec<Option<PublicListing>> =
        std::mem::take(listings).into_iter().map(Some).collect();
    listings.extend(
        sponsored
            .iter()
            .filter_map(|index| remaining[*index].take()),
    );
    listings.extend(remaining.into_iter().flatten());
}
