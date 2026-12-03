package destinations

import (
	"context"
	"errors"
	"fmt"
	"testing"
)

// livePlaces are the towns of the 14 published listings returned by
// GET https://api.better-guests.com/api/v1/listings on 1 December 2026, with the
// public (rounded) coordinates the API returns.
var livePlaces = []ListingPlace{
	{City: "Bradenton", Region: "Florida", Center: Point{27.5, -82.6}, Listings: 2},
	{City: "Gulf Breeze", Region: "Florida", Center: Point{30.38, -87.095}, Listings: 2},
	{City: "Kihei", Region: "Hawaii", Center: Point{20.71, -156.44}, Listings: 2},
	{City: "Cosby", Region: "Tennessee", Center: Point{35.8, -83.27}, Listings: 1},
	{City: "Gatlinburg", Region: "Tennessee", Center: Point{35.77, -83.36}, Listings: 1},
	{City: "Phoenix", Region: "Arizona", Center: Point{33.31, -111.99}, Listings: 1},
	{City: "Pompano Beach", Region: "Florida", Center: Point{26.21, -80.13}, Listings: 1},
	{City: "Sevier County", Region: "Tennessee", Center: Point{35.76, -83.66}, Listings: 1},
	{City: "Sevierville", Region: "Tennessee", Center: Point{35.9, -83.63}, Listings: 1},
	{City: "Southern Pines", Region: "North Carolina", Center: Point{35.21, -79.39}, Listings: 1},
	{City: "Tulsa", Region: "Oklahoma", Center: Point{36.04, -95.9}, Listings: 1},
}

type placesStub struct {
	places []ListingPlace
	calls  int
}

func (stub *placesStub) ListingPlaces(context.Context) ([]ListingPlace, error) {
	stub.calls++
	return stub.places, nil
}

type geocoderStub struct {
	answers map[string][]GeocodedPlace
	err     error
	calls   int
}

func (stub *geocoderStub) Geocode(_ context.Context, text string) ([]GeocodedPlace, error) {
	stub.calls++
	if stub.err != nil {
		return nil, stub.err
	}
	return stub.answers[text], nil
}

func newTestService(t *testing.T, geocoder Geocoder) *DestinationService {
	t.Helper()
	catalog, err := NewEmbeddedCatalog()
	if err != nil {
		t.Fatal(err)
	}
	return NewDestinationService(catalog, &placesStub{places: livePlaces}, geocoder)
}

func townsIn(destination Destination) []string {
	towns := []string{}
	for _, place := range livePlaces {
		inArea := destination.Area != nil && destination.Area.contains(place.Center)
		inRegion := destination.Region != "" && place.Region == destination.Region
		if inArea || inRegion {
			towns = append(towns, place.City)
		}
	}
	return towns
}

func TestEverySpellingOfTheSmokiesFindsTheSmokiesHomes(t *testing.T) {
	service := newTestService(t, &geocoderStub{})
	for _, text := range []string{
		"Smoky Mountains", "Smokey Mountains", "  smokey   MOUNTAINS ", "Great Smoky Mountains",
		"Great Smoky Mountains National Park", "The Smokies", "smokies", "Smoky Mountain", "Smoky Mountians",
	} {
		t.Run(text, func(t *testing.T) {
			destination, err := service.Resolve(context.Background(), text)
			if err != nil {
				t.Fatal(err)
			}
			if destination.ID != "great-smoky-mountains" {
				t.Fatalf("resolved to %s (%s)", destination.ID, destination.Label)
			}
			got := fmt.Sprint(townsIn(destination))
			if got != "[Cosby Gatlinburg Sevier County Sevierville]" {
				t.Fatalf("towns in the Smokies area = %s", got)
			}
		})
	}
}

func TestTownsResolveToThemselvesAndTheirNeighbours(t *testing.T) {
	service := newTestService(t, &geocoderStub{})
	cases := map[string]struct {
		id        string
		corrected bool
		includes  []string
		excludes  []string
	}{
		"Gatlinburg":      {id: "city:gatlinburg:tennessee", includes: []string{"Gatlinburg", "Cosby", "Sevierville"}, excludes: []string{"Southern Pines"}},
		"Gatlinberg":      {id: "city:gatlinburg:tennessee", corrected: true, includes: []string{"Gatlinburg"}},
		"Sevierville, TN": {id: "city:sevierville:tennessee", includes: []string{"Sevierville", "Sevier County"}, excludes: []string{"Tulsa"}},
		"pigeon forge":    {id: ""},
	}
	for text, test := range cases {
		t.Run(text, func(t *testing.T) {
			destination, err := service.Resolve(context.Background(), text)
			if test.id == "" {
				if !errors.Is(err, ErrUnknownDestination) {
					t.Fatalf("resolve %q = %+v, %v; want unknown without a geocoder answer", text, destination, err)
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			if destination.ID != test.id || (destination.Corrected != "") != test.corrected {
				t.Fatalf("destination = %s corrected=%q", destination.ID, destination.Corrected)
			}
			towns := fmt.Sprint(townsIn(destination))
			for _, town := range test.includes {
				if !contains(townsIn(destination), town) {
					t.Fatalf("%s area %s misses %s", text, towns, town)
				}
			}
			for _, town := range test.excludes {
				if contains(townsIn(destination), town) {
					t.Fatalf("%s area %s includes %s", text, towns, town)
				}
			}
		})
	}
}

func contains(items []string, wanted string) bool {
	for _, item := range items {
		if item == wanted {
			return true
		}
	}
	return false
}

func TestStatesMatchTheListingsOwnState(t *testing.T) {
	service := newTestService(t, &geocoderStub{})
	for _, text := range []string{"Tennessee", "tennesee", "TN"} {
		destination, err := service.Resolve(context.Background(), text)
		if err != nil {
			t.Fatal(err)
		}
		if destination.Kind != KindState || destination.Region != "Tennessee" || destination.Bounds == nil {
			t.Fatalf("%q = %+v", text, destination)
		}
		if got := fmt.Sprint(townsIn(destination)); got != "[Cosby Gatlinburg Sevier County Sevierville]" {
			t.Fatalf("%q towns = %s", text, got)
		}
	}
}

func TestShortNamesNeedAnExactMatch(t *testing.T) {
	service := newTestService(t, nil)
	if destination, err := service.Resolve(context.Background(), "ohio"); err != nil || destination.Region != "Ohio" {
		t.Fatalf("ohio = %+v, %v", destination, err)
	}
	if _, err := service.Resolve(context.Background(), "zoin"); !errors.Is(err, ErrUnknownDestination) {
		t.Fatalf("a four-letter typo must not be guessed, err = %v", err)
	}
}

// The geocoder's top answer for "Smokey Mountains" is a residential street near
// Durham, North Carolina (seen in Photon on 1 December 2026). Streets are never
// destinations, so an unknown place falls through to "not found" instead.
func TestGeocoderStreetsAreNeverDestinations(t *testing.T) {
	geocoder := &geocoderStub{answers: map[string][]GeocodedPlace{
		"Bat Cave Road": {{Name: "Bat Cave Road", ResultType: "street", Country: "US", Center: Point{35.92, -78.89}}},
		"Durham": {{Name: "Durham", Label: "Durham, NC, United States of America", Region: "North Carolina", Country: "US", ResultType: "city",
			Center: Point{35.996, -78.899}, Bounds: &Bounds{West: -79.0, South: 35.86, East: -78.75, North: 36.14}}},
		"Southern Pines area": {{Name: "Moore County", ResultType: "county", Country: "US", Center: Point{35.31, -79.48},
			Bounds: &Bounds{West: -79.77, South: 35.04, East: -79.18, North: 35.58}}},
	}}
	service := newTestService(t, geocoder)
	if _, err := service.Resolve(context.Background(), "Bat Cave Road"); !errors.Is(err, ErrUnknownDestination) {
		t.Fatalf("street resolved, err = %v", err)
	}
	durham, err := service.Resolve(context.Background(), "Durham")
	if err != nil || durham.Kind != KindCity || durham.Source != SourceGeocoder {
		t.Fatalf("durham = %+v, %v", durham, err)
	}
	if contains(townsIn(durham), "Southern Pines") {
		t.Fatal("Durham's area reaches Southern Pines, 75 km away")
	}
	county, err := service.Resolve(context.Background(), "Southern Pines area")
	if err != nil || county.Kind != KindCounty || !contains(townsIn(county), "Southern Pines") {
		t.Fatalf("county = %+v, %v", county, err)
	}
	if _, err := service.Resolve(context.Background(), "Durham"); err != nil || geocoder.calls != 3 {
		t.Fatalf("a repeated lookup must come from the cache: calls = %d, err = %v", geocoder.calls, err)
	}
}

func TestGeocoderOutageIsReportedNotHidden(t *testing.T) {
	service := newTestService(t, &geocoderStub{err: fmt.Errorf("%w: geoapify answered 503", ErrGeocoderUnavailable)})
	if _, err := service.Resolve(context.Background(), "Asheville"); !errors.Is(err, ErrGeocoderUnavailable) {
		t.Fatalf("err = %v", err)
	}
	if destination, err := service.Resolve(context.Background(), "Smokey Mountains"); err != nil || destination.ID != "great-smoky-mountains" {
		t.Fatalf("catalog places must not need the geocoder: %+v, %v", destination, err)
	}
	if _, err := service.Resolve(context.Background(), "   "); !errors.Is(err, ErrEmptyQuery) {
		t.Fatalf("empty err = %v", err)
	}
}

func TestSuggestionsRankPlacesWithHomes(t *testing.T) {
	service := newTestService(t, nil)
	cases := map[string]string{
		"smo":       "great-smoky-mountains",
		"smokey":    "great-smoky-mountains",
		"the smok":  "great-smoky-mountains",
		"gat":       "city:gatlinburg:tennessee",
		"tenn":      "state:tn",
		"sevierv":   "city:sevierville:tennessee",
		"bradentin": "city:bradenton:florida",
	}
	for text, want := range cases {
		suggestions, err := service.Suggest(context.Background(), text)
		if err != nil {
			t.Fatal(err)
		}
		if len(suggestions) == 0 || suggestions[0].ID != want {
			t.Fatalf("suggest %q = %+v, want %s first", text, suggestions, want)
		}
	}
	smokies, _ := service.Suggest(context.Background(), "smoky")
	if smokies[0].Listings != 4 {
		t.Fatalf("smokies listing count = %d, want 4", smokies[0].Listings)
	}
	none, _ := service.Suggest(context.Background(), "ohi")
	for _, suggestion := range none {
		if suggestion.ID == "state:oh" {
			t.Fatal("a state with no homes is suggested")
		}
	}
}

func TestListingPlacesAreCachedBriefly(t *testing.T) {
	catalog, _ := NewEmbeddedCatalog()
	places := &placesStub{places: livePlaces}
	service := NewDestinationService(catalog, places, nil)
	for range 5 {
		if _, err := service.Suggest(context.Background(), "gat"); err != nil {
			t.Fatal(err)
		}
	}
	if places.calls != 1 {
		t.Fatalf("listing places loaded %d times for five keystrokes", places.calls)
	}
}

func TestNormalizeAndEditDistance(t *testing.T) {
	if got := Normalize("  The   Smokies!! "); got != "smokies" {
		t.Fatalf("normalize = %q", got)
	}
	if got := Normalize("Señor Café, TN"); got != "senor cafe tn" {
		t.Fatalf("normalize accents = %q", got)
	}
	if got := Normalize("The"); got != "the" {
		t.Fatalf("a lone 'the' must stay, got %q", got)
	}
	for _, pair := range [][3]any{{"smokey", "smoky", 1}, {"mountians", "mountains", 1}, {"gatlinberg", "gatlinburg", 1}, {"zion", "ohio", 3}} {
		if got := EditDistance(pair[0].(string), pair[1].(string)); got != pair[2].(int) {
			t.Fatalf("distance %v = %d", pair, got)
		}
	}
}

func TestCatalogEntriesAreWellFormed(t *testing.T) {
	catalog, err := NewEmbeddedCatalog()
	if err != nil {
		t.Fatal(err)
	}
	seen := map[string]string{}
	for _, entry := range catalog.Entries() {
		if entry.OSM == "" || entry.MarginKm <= 0 || entry.Bounds.North-entry.Bounds.South > 5 {
			t.Fatalf("entry %s is missing its source or has an unlikely box", entry.ID)
		}
		for _, alias := range entry.Aliases {
			key := Normalize(alias)
			if other, taken := seen[key]; taken {
				t.Fatalf("alias %q belongs to both %s and %s", alias, other, entry.ID)
			}
			seen[key] = entry.ID
		}
	}
}
