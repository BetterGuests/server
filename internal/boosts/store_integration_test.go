package boosts

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"
)

type integrationEnv struct {
	ctx   context.Context
	pool  *pgxpool.Pool
	admin *pgxpool.Pool
	host  uuid.UUID
	run   string
}

func openIntegration(t *testing.T) integrationEnv {
	t.Helper()
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	superuserURL := os.Getenv("TEST_SUPERUSER_DATABASE_URL")
	if databaseURL == "" || superuserURL == "" {
		t.Skip("set TEST_DATABASE_URL and TEST_SUPERUSER_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	t.Cleanup(cancel)
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(pool.Close)
	admin, err := pgxpool.New(ctx, superuserURL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(admin.Close)
	return integrationEnv{ctx: ctx, pool: pool, admin: admin, host: dbtest.SignedUpAccount(t, ctx, pool), run: dbtest.UniqueStreetCode()}
}

func (env integrationEnv) publishedListing(t *testing.T, title string) uuid.UUID {
	t.Helper()
	created, err := listings.NewListingService(listings.NewPostgresListingStore(env.pool)).CreateListing(env.ctx, env.host, listings.CreateListingInput{
		Title: title + " " + env.run, Description: "A listing used by the boost integration test.",
		Address: listings.Address{Line1: title + " Way " + env.run, City: "Boostville", Region: "Tennessee", CountryCode: "US", Latitude: 35.9, Longitude: -83.6},
		Type:    listings.EntirePlace, PropertyType: listings.Cabin, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 1, Beds: 1, Bathrooms: 1,
		Amenities: []listings.Amenity{listings.WiFi},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := env.admin.Exec(env.ctx, `UPDATE app.listings SET status = 'published', nightly_price_cents = 15000, published_at = now() WHERE id = $1`, created.ID); err != nil {
		t.Fatal(err)
	}
	return created.ID
}

func TestBoostedListingsLeadSearchAndFillFeaturedRows(t *testing.T) {
	env := openIntegration(t)
	plain := env.publishedListing(t, "Plain")
	spotlight := env.publishedListing(t, "Spotlight")
	premier := env.publishedListing(t, "Premier")
	store := NewPostgresStore(env.pool)
	service := NewService(store, &fakeCharger{hasCard: true})
	if _, err := service.Purchase(env.ctx, env.host, spotlight, "spotlight", true); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Purchase(env.ctx, env.host, premier, "premier", true); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Purchase(env.ctx, env.host, premier, "featured", true); !errors.Is(err, ErrAlreadyBoosted) {
		t.Fatalf("second boost err = %v", err)
	}

	listingStore := listings.NewPostgresListingStore(env.pool)
	result, err := listingStore.SearchPublished(env.ctx, listings.SearchFilter{Region: "Tennessee", Guests: 1})
	if err != nil {
		t.Fatal(err)
	}
	position := map[uuid.UUID]int{}
	sponsored := map[uuid.UUID]bool{}
	for index, listing := range result.Listings {
		position[listing.ID] = index
		sponsored[listing.ID] = listing.Sponsored
	}
	if position[premier] > position[spotlight] || position[spotlight] > position[plain] {
		t.Fatalf("order premier=%d spotlight=%d plain=%d", position[premier], position[spotlight], position[plain])
	}
	if !sponsored[premier] || !sponsored[spotlight] || sponsored[plain] {
		t.Fatalf("sponsored flags = %v", sponsored)
	}

	home, err := listingStore.ListFeatured(env.ctx, 2, 12)
	if err != nil {
		t.Fatal(err)
	}
	if !containsListing(home, premier) || containsListing(home, spotlight) || containsListing(home, plain) {
		t.Fatalf("home row = %v", titlesOf(home))
	}
	saved, err := listingStore.ListFeatured(env.ctx, 3, 12)
	if err != nil || !containsListing(saved, premier) {
		t.Fatalf("saved row = %v, %v", titlesOf(saved), err)
	}
}

func TestOnlyTheOwnerCanBoostAndExpiredBoostsStopLeading(t *testing.T) {
	env := openIntegration(t)
	listingID := env.publishedListing(t, "Owned")
	other := dbtest.SignedUpAccount(t, env.ctx, env.pool)
	service := NewService(NewPostgresStore(env.pool), &fakeCharger{hasCard: true})
	if _, err := service.Purchase(env.ctx, other, listingID, "spotlight", false); !errors.Is(err, ErrNotOwner) {
		t.Fatalf("stranger err = %v", err)
	}
	boost, err := service.Purchase(env.ctx, env.host, listingID, "spotlight", false)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := env.admin.Exec(env.ctx, `UPDATE app.listing_boosts SET ends_at = now() - interval '1 minute', starts_at = now() - interval '31 days' WHERE id = $1`, boost.ID); err != nil {
		t.Fatal(err)
	}
	featured, err := listings.NewPostgresListingStore(env.pool).ListFeatured(env.ctx, 1, 12)
	if err != nil {
		t.Fatal(err)
	}
	if containsListing(featured, listingID) {
		t.Fatal("expired boost still featured")
	}
	if _, err := service.Renew(env.ctx); err != nil {
		t.Fatal(err)
	}
	var status string
	if err := env.admin.QueryRow(env.ctx, `SELECT status FROM app.listing_boosts WHERE id = $1`, boost.ID).Scan(&status); err != nil || status != StatusEnded {
		t.Fatalf("status = %q, %v", status, err)
	}
}

func containsListing(found []listings.PublicListing, id uuid.UUID) bool {
	for _, listing := range found {
		if listing.ID == id {
			return true
		}
	}
	return false
}

func titlesOf(found []listings.PublicListing) []string {
	out := []string{}
	for _, listing := range found {
		out = append(out, listing.Title)
	}
	return out
}
