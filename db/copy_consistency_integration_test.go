package db_test

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"
)

// TestUpdatesCannotRepointCopiedColumns checks that an owner can't change a
// row's key or copied columns to point at something they don't own. See
// docs/data-copies.md (separate PR).
func TestUpdatesCannotRepointCopiedColumns(t *testing.T) {
	appURL := os.Getenv("TEST_DATABASE_URL")
	superURL := os.Getenv("TEST_SUPERUSER_DATABASE_URL")
	if appURL == "" || superURL == "" {
		t.Skip("set TEST_DATABASE_URL and TEST_SUPERUSER_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	pool, err := pgxpool.New(ctx, appURL)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()
	admin, err := pgx.Connect(ctx, superURL)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = admin.Close(ctx) }()

	hostID, otherHostID, guestID, otherGuestID := uuid.New(), uuid.New(), uuid.New(), uuid.New()
	dbtest.SignUp(t, ctx, pool, hostID, otherHostID, guestID, otherGuestID)
	newListing := func(owner uuid.UUID) uuid.UUID {
		t.Helper()
		listing, err := listings.NewListingService(listings.NewPostgresListingStore(pool)).CreateListing(ctx, owner, listings.CreateListingInput{
			Title: "Copy Check House", Description: "A listing used by the copied-column integration test.",
			Address: listings.Address{Line1: "1 Test Way " + dbtest.UniqueStreetCode(), City: "Phoenix", CountryCode: "US", Latitude: 33.4, Longitude: -112.1},
			Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 4,
			MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
			Amenities: []listings.Amenity{listings.WiFi},
		})
		if err != nil {
			t.Fatal(err)
		}
		return listing.ID
	}
	asAdmin := func(query string, args ...any) {
		t.Helper()
		if _, err := admin.Exec(ctx, query, args...); err != nil {
			t.Fatal(err)
		}
	}
	refused := func(t *testing.T, actorID uuid.UUID, query string, args ...any) {
		t.Helper()
		err := db.WithUserTx(ctx, pool, actorID.String(), func(tx pgx.Tx) error {
			_, err := tx.Exec(ctx, query, args...)
			return err
		})
		var pgErr *pgconn.PgError
		if !errors.As(err, &pgErr) || pgErr.Code != "42501" {
			t.Fatalf("expected a row-level security refusal, got %v", err)
		}
	}

	t.Run("a host can't move an arrival guide onto another host's listing", func(t *testing.T) {
		own, theirs := newListing(hostID), newListing(otherHostID)
		asAdmin(`INSERT INTO app.listing_arrival_guides (listing_id, host_id, entry_instructions, updated_at) VALUES ($1, $2, 'Lockbox by the door', now())`, own, hostID)
		refused(t, hostID, `UPDATE app.listing_arrival_guides SET listing_id = $1 WHERE listing_id = $2`, theirs, own)
		if err := db.WithUserTx(ctx, pool, hostID.String(), func(tx pgx.Tx) error {
			_, err := tx.Exec(ctx, `UPDATE app.listing_arrival_guides SET entry_instructions = 'Code is 1234' WHERE listing_id = $1`, own)
			return err
		}); err != nil {
			t.Fatalf("host can no longer edit their own guide: %v", err)
		}
	})

	t.Run("an account can't attach its name to someone else's verification", func(t *testing.T) {
		mine, theirs := uuid.New(), uuid.New()
		asAdmin(`INSERT INTO app.identity_verifications (id, account_id, persona_inquiry_id, status) VALUES ($1, $2, $3, 'completed'), ($4, $5, $6, 'completed')`,
			mine, guestID, "inq_"+uuid.NewString(), theirs, otherGuestID, "inq_"+uuid.NewString())
		asAdmin(`INSERT INTO app.identity_names (verification_id, account_id, first_name, middle_name, last_name, suffix, verified_at) VALUES ($1, $2, 'Test', '', 'Guest', '', now())`, mine, guestID)
		refused(t, guestID, `UPDATE app.identity_names SET verification_id = $1 WHERE verification_id = $2`, theirs, mine)
	})
}
