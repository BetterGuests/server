package listings

import "testing"

func listingAt(title string, tier int) PublicListing {
	return PublicListing{Title: title, boostTier: tier, Sponsored: tier > 0}
}

func titles(listings []PublicListing) []string {
	out := make([]string, len(listings))
	for index, listing := range listings {
		out[index] = listing.Title
	}
	return out
}

func equalTitles(got, want []string) bool {
	if len(got) != len(want) {
		return false
	}
	for index := range got {
		if got[index] != want[index] {
			return false
		}
	}
	return true
}

func TestPromoteSponsoredLeadsWithTheHighestTiersUpToTheLimit(t *testing.T) {
	results := []PublicListing{
		listingAt("near", 0), listingAt("spot-a", 1), listingAt("far", 0),
		listingAt("premier", 3), listingAt("spot-b", 1), listingAt("featured", 2), listingAt("spot-c", 1),
	}
	promoteSponsored(results, 3)
	want := []string{"premier", "featured", "spot-a", "near", "far", "spot-b", "spot-c"}
	if got := titles(results); !equalTitles(got, want) {
		t.Fatalf("order = %v, want %v", got, want)
	}
}

func TestPromoteSponsoredLeavesUnboostedResultsAlone(t *testing.T) {
	results := []PublicListing{listingAt("a", 0), listingAt("b", 0), listingAt("c", 0)}
	promoteSponsored(results, 3)
	if got := titles(results); !equalTitles(got, []string{"a", "b", "c"}) {
		t.Fatalf("order = %v", got)
	}
}

func TestOrderByBoostKeepsOrganicOrderWithinATier(t *testing.T) {
	results := []PublicListing{listingAt("a", 0), listingAt("b", 2), listingAt("c", 0), listingAt("d", 2)}
	orderByBoost(results)
	if got := titles(results); !equalTitles(got, []string{"b", "d", "a", "c"}) {
		t.Fatalf("order = %v", got)
	}
}

func TestPlacementsNeedTheRightTier(t *testing.T) {
	cases := map[string]int{PlacementSearch: 1, PlacementMap: 1, PlacementHome: 2, PlacementSaved: 3}
	for placement, want := range cases {
		if got, ok := PlacementMinTier(placement); !ok || got != want {
			t.Errorf("%s = %d, %v", placement, got, ok)
		}
	}
	if _, ok := PlacementMinTier("footer"); ok {
		t.Error("unknown placement accepted")
	}
}

func TestFeaturedLimitIsBounded(t *testing.T) {
	cases := map[int]int{0: defaultFeaturedLimit, -4: defaultFeaturedLimit, 5: 5, 500: maxFeaturedLimit}
	for in, want := range cases {
		if got := clampFeaturedLimit(in); got != want {
			t.Errorf("clamp(%d) = %d, want %d", in, got, want)
		}
	}
}
