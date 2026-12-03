package listings

import (
	"context"
	"encoding/json"
	"math"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/destinations"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"
)

// TestSmokeyMountainsSearchFindsTheSmokiesHomes reproduces the reported failure
// with the towns, states and public coordinates of the live listings: searching
// "Smokey Mountains" used to show no homes. It must return the four homes in and
// around the Great Smoky Mountains and none elsewhere.
func TestSmokeyMountainsSearchFindsTheSmokiesHomes(t *testing.T) {
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	superuserURL := os.Getenv("TEST_SUPERUSER_DATABASE_URL")
	if databaseURL == "" || superuserURL == "" {
		t.Skip("set TEST_DATABASE_URL and TEST_SUPERUSER_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()
	admin, err := pgxpool.New(ctx, superuserURL)
	if err != nil {
		t.Fatal(err)
	}
	defer admin.Close()

	hostID, guestID := uuid.New(), uuid.New()
	dbtest.SignUp(t, ctx, pool, hostID, guestID)
	listingService := NewListingService(NewPostgresListingStore(pool))
	run := dbtest.UniqueStreetCode()
	homes := []struct {
		title, city, region string
		lat, lon            float64
		guests              int
	}{
		{"Skyline Pool Lodge " + run, "Gatlinburg", "Tennessee", 35.77, -83.36, 8},
		{"Splash Mountain Pool Cabin " + run, "Sevierville", "Tennessee", 35.9, -83.63, 10},
		{"Friends Smoky Mountain Retreat " + run, "Cosby", "Tennessee", 35.8, -83.27, 6},
		{"Creekside Escape " + run, "Sevier County", "Tennessee", 35.76, -83.66, 4},
		{"The Charming Pines Hideaway " + run, "Southern Pines", "North Carolina", 35.21, -79.39, 6},
		{"Cowboy Inn " + run, "Tulsa", "Oklahoma", 36.04, -95.9, 4},
		{"Precise Hollow " + run, "Precise Hollow", "Oklahoma", 36.1712, -95.3617, 4},
	}
	ids := map[string]uuid.UUID{}
	for index, home := range homes {
		created, err := listingService.CreateListing(ctx, hostID, CreateListingInput{
			Title: home.title, Description: "A listing used by the destination search integration test.",
			Address: Address{Line1: home.city + " Way " + run + string(rune('a'+index)), City: home.city, Region: home.region, CountryCode: "US", Latitude: home.lat, Longitude: home.lon},
			Type:    EntirePlace, PropertyType: Cabin, MaxGuests: home.guests,
			MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1,
			Amenities: []Amenity{WiFi},
		})
		if err != nil {
			t.Fatal(err)
		}
		if _, err := admin.Exec(ctx, `UPDATE app.listings SET status = 'published', nightly_price_cents = 15000, published_at = now() WHERE id = $1`, created.ID); err != nil {
			t.Fatal(err)
		}
		ids[home.city] = created.ID
	}
	smokies := []uuid.UUID{ids["Gatlinburg"], ids["Sevierville"], ids["Cosby"], ids["Sevier County"]}

	catalog, err := destinations.NewEmbeddedCatalog()
	if err != nil {
		t.Fatal(err)
	}
	resolver := destinations.NewDestinationService(catalog, destinations.NewPostgresDestinationStore(pool), nil)
	store := NewPostgresListingStore(pool)
	handler := NewHTTPHandler(nil).WithSearch(NewPublicListingService(store, nil).WithSearcher(store), resolver, resolver)

	search := func(t *testing.T, params url.Values) searchResponse {
		t.Helper()
		recorder := httptest.NewRecorder()
		started := time.Now()
		handler.Search(recorder, httptest.NewRequest(http.MethodGet, "/api/v1/listings/search?"+params.Encode(), nil))
		t.Logf("%s took %s", params.Encode(), time.Since(started).Round(time.Millisecond))
		if recorder.Code != http.StatusOK {
			t.Fatalf("status %d: %s", recorder.Code, recorder.Body.String())
		}
		var body searchResponse
		if err := json.NewDecoder(recorder.Body).Decode(&body); err != nil {
			t.Fatal(err)
		}
		return body
	}
	found := func(body searchResponse) map[uuid.UUID]bool {
		seen := map[uuid.UUID]bool{}
		for _, listing := range body.Listings {
			if seen[listing.ID] {
				t.Fatalf("listing %s returned twice", listing.ID)
			}
			seen[listing.ID] = true
		}
		return seen
	}
	requireSmokies := func(t *testing.T, body searchResponse) {
		t.Helper()
		seen := found(body)
		for _, id := range smokies {
			if !seen[id] {
				t.Fatalf("a Smokies home is missing from %d results", len(body.Listings))
			}
		}
		for _, city := range []string{"Southern Pines", "Tulsa"} {
			if seen[ids[city]] {
				t.Fatalf("%s home returned for a Smokies search", city)
			}
		}
	}

	for _, text := range []string{"Smokey Mountains", "Smoky Mountains", "The Smokies", "Great Smoky Mountains National Park", "smokey mountians"} {
		t.Run(text, func(t *testing.T) {
			body := search(t, url.Values{"q": {text}})
			if body.Status != SearchOK || body.Destination == nil || body.Destination.ID != "great-smoky-mountains" {
				t.Fatalf("status = %s destination = %+v", body.Status, body.Destination)
			}
			requireSmokies(t, body)
		})
	}

	t.Run("Gatlinburg lists nearer homes first", func(t *testing.T) {
		body := search(t, url.Values{"q": {"Gatlinburg, TN"}})
		order := map[uuid.UUID]int{}
		for index, listing := range body.Listings {
			order[listing.ID] = index
		}
		if body.Status != SearchOK || order[ids["Gatlinburg"]] > order[ids["Sevierville"]] {
			t.Fatalf("status = %s, Gatlinburg home at %d after Sevierville at %d", body.Status, order[ids["Gatlinburg"]], order[ids["Sevierville"]])
		}
		if _, far := order[ids["Southern Pines"]]; far {
			t.Fatal("a home 370 km away is in a Gatlinburg search")
		}
	})

	t.Run("a state matches on the listing's state", func(t *testing.T) {
		body := search(t, url.Values{"q": {"Tennessee"}})
		requireSmokies(t, body)
	})

	t.Run("guests too many for every home", func(t *testing.T) {
		body := search(t, url.Values{"q": {"Smokey Mountains"}, "guests": {"12"}})
		if body.Status != SearchTooManyGuests || len(body.Listings) != 0 || body.Counts.InArea < 4 {
			t.Fatalf("status = %s counts = %+v", body.Status, body.Counts)
		}
	})

	t.Run("a booked home is left out for those dates only", func(t *testing.T) {
		if _, err := admin.Exec(ctx, `INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on) VALUES ($1,$2,$3,'confirmed','2027-02-05','2027-02-08')`,
			uuid.New(), ids["Cosby"], guestID); err != nil {
			t.Fatal(err)
		}
		during := search(t, url.Values{"q": {"Smokey Mountains"}, "check_in": {"2027-02-06"}, "check_out": {"2027-02-09"}})
		if found(during)[ids["Cosby"]] || !found(during)[ids["Gatlinburg"]] || during.Counts.Matching >= during.Counts.InArea {
			t.Fatalf("booked home shown as free: counts = %+v", during.Counts)
		}
		after := search(t, url.Values{"q": {"Smokey Mountains"}, "check_in": {"2027-02-08"}, "check_out": {"2027-02-10"}})
		if !found(after)[ids["Cosby"]] {
			t.Fatal("home free from the day the other stay checks out is missing")
		}
	})

	t.Run("search this area returns only homes inside the map", func(t *testing.T) {
		body := search(t, url.Values{"bbox": {"-83.70,35.70,-83.50,35.95"}})
		seen := found(body)
		if !seen[ids["Sevierville"]] || !seen[ids["Sevier County"]] || seen[ids["Cosby"]] || seen[ids["Gatlinburg"]] {
			t.Fatalf("area results = %d", len(body.Listings))
		}
	})

	t.Run("a tight map box cannot find a home's exact location", func(t *testing.T) {
		// The home is at 36.1712, -95.3617; the public sees 36.17, -95.36. A box
		// around the exact point that leaves out the rounded one finds nothing.
		exact := search(t, url.Values{"bbox": {"-95.3620,36.1710,-95.3615,36.1715"}})
		if found(exact)[ids["Precise Hollow"]] {
			t.Fatal("search matched the exact coordinates, not the public rounded ones")
		}
		public := search(t, url.Values{"bbox": {"-95.3650,36.1650,-95.3550,36.1750"}})
		if !found(public)[ids["Precise Hollow"]] {
			t.Fatal("a box around the public location misses the home")
		}
		town := search(t, url.Values{"q": {"Precise Hollow"}})
		if town.Destination == nil || town.Destination.Center.Latitude != 36.17 || town.Destination.Center.Longitude != -95.36 {
			t.Fatalf("town centre = %+v, want the rounded public point", town.Destination)
		}
	})

	t.Run("a place with no homes says so", func(t *testing.T) {
		body := search(t, url.Values{"q": {"Yosemite"}})
		if body.Status != SearchNoListingsInArea || body.Destination == nil || body.Destination.Bounds == nil {
			t.Fatalf("status = %s destination = %+v", body.Status, body.Destination)
		}
	})

	t.Run("an unknown place comes back with suggestions, not an empty map", func(t *testing.T) {
		body := search(t, url.Values{"q": {"Smoky Mountain Railroad Depot"}})
		if body.Status != SearchUnknownDestination {
			t.Fatalf("status = %s", body.Status)
		}
	})

	t.Run("the coordinates sent to the public stay rounded", func(t *testing.T) {
		body := search(t, url.Values{"q": {"Gatlinburg"}})
		for _, listing := range body.Listings {
			for _, value := range []float64{listing.Location.Latitude, listing.Location.Longitude} {
				if math.Abs(value*100-math.Round(value*100)) > 1e-6 {
					t.Fatalf("coordinates %v are more precise than the public listing", listing.Location)
				}
			}
		}
	})
}
