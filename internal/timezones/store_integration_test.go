package timezones_test

import (
	"context"
	"errors"
	"os"
	"slices"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/BetterGuests/BetterGuests-Server/internal/stays"
	"github.com/BetterGuests/BetterGuests-Server/internal/timezones"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"
)

func testPool(t *testing.T, ctx context.Context, variable string) *pgxpool.Pool {
	t.Helper()
	databaseURL := os.Getenv(variable)
	if databaseURL == "" {
		t.Skip("set " + variable + " through go run ./cmd/dev test")
	}
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(pool.Close)
	return pool
}

func easternListingInSantaMonica(t *testing.T, ctx context.Context, app *pgxpool.Pool) listings.Listing {
	t.Helper()
	signUp := "user_" + uuid.NewString()
	hostID := accounts.DeterministicID(signUp)
	if err := accounts.NewPostgresAccountStore(app).Ensure(ctx, accounts.Account{ID: hostID, ClerkUserID: signUp}); err != nil {
		t.Fatal(err)
	}
	listing, err := listings.NewListingService(listings.NewPostgresListingStore(app)).CreateListing(ctx, hostID, listings.CreateListingInput{
		Title: "Zone House", Description: "A listing created before time zones followed the address.",
		Address: listings.Address{Line1: dbtest.UniqueStreetCode(), City: "Santa Monica", Region: "CA", CountryCode: "US", Latitude: 34.0119, Longitude: -118.4965},
		Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 2, MinimumAgeToBook: 21, Bedrooms: 1, Beds: 1, Bathrooms: 1,
	})
	if err != nil {
		t.Fatal(err)
	}
	return listing
}

func TestTheDatabaseAdminMovesOnlyListingsWithoutAnArrivalGuide(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	app := testPool(t, ctx, "TEST_DATABASE_URL")
	admin := testPool(t, ctx, "TEST_SUPERUSER_DATABASE_URL")
	untouched := easternListingInSantaMonica(t, ctx, app)
	guided := easternListingInSantaMonica(t, ctx, app)
	if err := stays.NewPostgresStayStore(app).SaveGuide(ctx, guided.HostID, guided.ID, stays.GuideInput{
		Schedule:       stays.Schedule{CheckInTime: "16:00", CheckOutTime: "11:00", TimeZone: stays.DefaultTimeZone},
		ArrivalDetails: stays.ArrivalDetails{EntryInstructions: "Lockbox"},
	}, time.Now()); err != nil {
		t.Fatal(err)
	}
	locator, err := timezones.NewTimeZoneService()
	if err != nil {
		t.Fatal(err)
	}
	service := timezones.NewTimeZoneBackfillService(locator, timezones.NewPostgresTimeZoneStore(admin))

	report, err := service.Apply(ctx)
	if err != nil {
		t.Fatal(err)
	}

	if !slices.Contains(report.Changed, untouched.ID) || slices.Contains(report.Changed, guided.ID) {
		t.Fatalf("changed %v, want %s and not %s", report.Changed, untouched.ID, guided.ID)
	}
	for id, want := range map[uuid.UUID]string{untouched.ID: "America/Los_Angeles", guided.ID: stays.DefaultTimeZone} {
		var zone string
		if err := admin.QueryRow(ctx, `SELECT time_zone FROM app.listings WHERE id = $1`, id).Scan(&zone); err != nil {
			t.Fatal(err)
		}
		if zone != want {
			t.Fatalf("listing %s is on %q, want %q", id, zone, want)
		}
	}
	again, err := service.Apply(ctx)
	if err != nil || slices.Contains(again.Changed, untouched.ID) {
		t.Fatalf("second run changed %v, error %v", again.Changed, err)
	}
}

func TestARoleBoundByRowSecurityIsRefusedInsteadOfSeeingNoListings(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	store := timezones.NewPostgresTimeZoneStore(testPool(t, ctx, "TEST_DATABASE_URL"))

	if _, err := store.ListingsOnZone(ctx, stays.DefaultTimeZone); !errors.Is(err, timezones.ErrNotDatabaseAdmin) {
		t.Fatalf("expected ErrNotDatabaseAdmin, got %v", err)
	}
}
