package listings

import (
	"context"
	"errors"
	"os"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
)

func TestHostCanDeleteOnlyAnUntouchedListing(t *testing.T) {
	ctx, service := publishFixture(t)
	draft := func() Listing {
		t.Helper()
		listing, err := service.CreateListing(ctx, signedUpHost(t, ctx, service), CreateListingInput{
			Title: "Delete House", Description: "A complete listing used by the delete integration test.",
			Address: Address{Line1: dbtest.UniqueStreetCode()[:8] + " Delete Way", City: "Phoenix", CountryCode: "US", Latitude: 33.4, Longitude: -112.1},
			Type:    EntirePlace, PropertyType: House, MaxGuests: 4, MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		})
		if err != nil {
			t.Fatal(err)
		}
		return listing
	}

	t.Run("another account is refused", func(t *testing.T) {
		listing := draft()
		if err := service.DeleteListing(ctx, uuid.New(), listing.ID); !errors.Is(err, ErrNotListingOwner) && !errors.Is(err, ErrListingNotFound) {
			t.Fatalf("stranger delete = %v", err)
		}
		if err := service.DeleteListing(ctx, listing.HostID, listing.ID); err != nil {
			t.Fatalf("the host must still be able to delete it: %v", err)
		}
	})

	t.Run("a draft with photos is removed for good", func(t *testing.T) {
		listing := draft()
		priceAndPicture(t, ctx, service, listing)
		if err := service.DeleteListing(ctx, listing.HostID, listing.ID); err != nil {
			t.Fatal(err)
		}
		if err := service.DeleteListing(ctx, listing.HostID, listing.ID); !errors.Is(err, ErrListingNotFound) {
			t.Fatalf("second delete = %v", err)
		}
	})

	t.Run("a draft with an ownership document takes the document with it", func(t *testing.T) {
		listing := draft()
		approveProof(t, ctx, listing)
		if err := service.DeleteListing(ctx, listing.HostID, listing.ID); err != nil {
			t.Fatalf("delete with proof = %v", err)
		}
		if err := service.DeleteListing(ctx, listing.HostID, listing.ID); !errors.Is(err, ErrListingNotFound) {
			t.Fatalf("second delete = %v", err)
		}
	})

	t.Run("a published listing nobody has touched is removed for good", func(t *testing.T) {
		listing := draft()
		priceAndPicture(t, ctx, service, listing)
		approveProof(t, ctx, listing)
		if err := service.PublishListing(ctx, listing.HostID, listing.ID); err != nil {
			t.Fatal(err)
		}
		if err := service.DeleteListing(ctx, listing.HostID, listing.ID); err != nil {
			t.Fatalf("delete published = %v", err)
		}
		if err := service.DeleteListing(ctx, listing.HostID, listing.ID); !errors.Is(err, ErrListingNotFound) {
			t.Fatalf("second delete = %v", err)
		}
	})
}

func stayFor(t *testing.T, ctx context.Context, listing Listing, status string, startsInDays int) {
	t.Helper()
	superuserURL := os.Getenv("TEST_SUPERUSER_DATABASE_URL")
	if superuserURL == "" {
		t.Skip("set TEST_SUPERUSER_DATABASE_URL through go run ./cmd/dev test")
	}
	admin, err := pgx.Connect(ctx, superuserURL)
	if err != nil {
		t.Fatal(err)
	}
	defer admin.Close(ctx)
	guestID := uuid.New()
	if _, err := admin.Exec(ctx, `INSERT INTO app.accounts (id, clerk_user_id) VALUES ($1, $2)`, guestID, "user_test_"+guestID.String()); err != nil {
		t.Fatal(err)
	}
	_, err = admin.Exec(ctx,
		`INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on, completed_at)
		 VALUES ($1, $2, $3, $4, CURRENT_DATE + $5::integer, CURRENT_DATE + $5::integer + 2,
		         CASE WHEN $4 = 'completed' THEN now() END)`,
		uuid.New(), listing.ID, guestID, status, startsInDays)
	if err != nil {
		t.Fatal(err)
	}
}

func hostListingIDs(t *testing.T, ctx context.Context, service *ListingService, hostID uuid.UUID) []uuid.UUID {
	t.Helper()
	found, err := service.store.(*PostgresListingStore).ListForHost(ctx, hostID)
	if err != nil {
		t.Fatal(err)
	}
	ids := make([]uuid.UUID, 0, len(found))
	for _, listing := range found {
		ids = append(ids, listing.ID)
	}
	return ids
}

func TestListingWithHistoryIsRemovedFromTheHostInsteadOfDeleted(t *testing.T) {
	ctx, service := publishFixture(t)
	publishedListing := func() Listing {
		t.Helper()
		listing, err := service.CreateListing(ctx, signedUpHost(t, ctx, service), CreateListingInput{
			Title: "History House", Description: "A complete listing used by the archive integration test.",
			Address: Address{Line1: dbtest.UniqueStreetCode()[:8] + " Archive Way", City: "Phoenix", CountryCode: "US", Latitude: 33.4, Longitude: -112.1},
			Type:    EntirePlace, PropertyType: House, MaxGuests: 4, MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		})
		if err != nil {
			t.Fatal(err)
		}
		priceAndPicture(t, ctx, service, listing)
		approveProof(t, ctx, listing)
		if err := service.PublishListing(ctx, listing.HostID, listing.ID); err != nil {
			t.Fatal(err)
		}
		return listing
	}
	contains := func(ids []uuid.UUID, id uuid.UUID) bool {
		for _, candidate := range ids {
			if candidate == id {
				return true
			}
		}
		return false
	}

	t.Run("a finished stay keeps its records and leaves the host's list and search", func(t *testing.T) {
		listing := publishedListing()
		stayFor(t, ctx, listing, "completed", -10)
		if err := service.DeleteListing(ctx, listing.HostID, listing.ID); err != nil {
			t.Fatalf("delete with history = %v", err)
		}
		if contains(hostListingIDs(t, ctx, service, listing.HostID), listing.ID) {
			t.Fatal("the removed listing is still in the host's list")
		}
		published, err := service.store.(*PostgresListingStore).ListPublished(ctx)
		if err != nil {
			t.Fatal(err)
		}
		for _, public := range published {
			if public.ID == listing.ID {
				t.Fatal("the removed listing is still public")
			}
		}
		if err := service.DeleteListing(ctx, listing.HostID, listing.ID); err != nil {
			t.Fatalf("removing twice must stay quiet: %v", err)
		}
	})

	t.Run("an upcoming stay still blocks removal", func(t *testing.T) {
		listing := publishedListing()
		stayFor(t, ctx, listing, "confirmed", 20)
		err := service.DeleteListing(ctx, listing.HostID, listing.ID)
		if !errors.Is(err, ErrRemoveUpcoming) || !errors.Is(err, ErrListingInUse) {
			t.Fatalf("delete with an upcoming stay = %v", err)
		}
		if !contains(hostListingIDs(t, ctx, service, listing.HostID), listing.ID) {
			t.Fatal("a refused removal must leave the listing in the host's list")
		}
	})

	t.Run("a removed listing cannot be published again", func(t *testing.T) {
		listing := publishedListing()
		stayFor(t, ctx, listing, "completed", -10)
		if err := service.DeleteListing(ctx, listing.HostID, listing.ID); err != nil {
			t.Fatal(err)
		}
		if err := service.PublishListing(ctx, listing.HostID, listing.ID); !errors.Is(err, ErrListingNotFound) {
			t.Fatalf("publish after removal = %v", err)
		}
	})

	t.Run("another account cannot remove it", func(t *testing.T) {
		listing := publishedListing()
		stayFor(t, ctx, listing, "completed", -10)
		if err := service.DeleteListing(ctx, uuid.New(), listing.ID); !errors.Is(err, ErrNotListingOwner) && !errors.Is(err, ErrListingNotFound) {
			t.Fatalf("stranger removal = %v", err)
		}
	})
}

func TestRemovedListingKeepsOnlyWhatThePaymentsNeed(t *testing.T) {
	ctx, service := publishFixture(t)
	store := service.store.(*PostgresListingStore)
	superuserURL := os.Getenv("TEST_SUPERUSER_DATABASE_URL")
	if superuserURL == "" {
		t.Skip("set TEST_SUPERUSER_DATABASE_URL through go run ./cmd/dev test")
	}
	admin, err := pgx.Connect(ctx, superuserURL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { admin.Close(ctx) })

	removedListing := func(daysAgo int) Listing {
		t.Helper()
		listing, err := service.CreateListing(ctx, signedUpHost(t, ctx, service), CreateListingInput{
			Title: "Purge House", Description: "A complete listing used by the purge integration test.",
			Address: Address{Line1: dbtest.UniqueStreetCode()[:8] + " Purge Way", City: "Phoenix", PostalCode: "85016", CountryCode: "US", Latitude: 33.4567, Longitude: -112.1234},
			Type:    EntirePlace, PropertyType: House, MaxGuests: 4, MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		})
		if err != nil {
			t.Fatal(err)
		}
		priceAndPicture(t, ctx, service, listing)
		approveProof(t, ctx, listing)
		if err := service.PublishListing(ctx, listing.HostID, listing.ID); err != nil {
			t.Fatal(err)
		}
		stayFor(t, ctx, listing, "completed", -daysAgo-5)
		if _, err := admin.Exec(ctx, `INSERT INTO app.listing_arrival_guides (listing_id, host_id, entry_instructions, entry_code, wifi_name, wifi_password, checkout_instructions, updated_at)
			VALUES ($1, $2, 'Lockbox', '4821', 'Wifi', 'secret', 'Lock up', now())`, listing.ID, listing.HostID); err != nil {
			t.Fatal(err)
		}
		if err := service.DeleteListing(ctx, listing.HostID, listing.ID); err != nil {
			t.Fatal(err)
		}
		if _, err := admin.Exec(ctx, `UPDATE app.listings SET archived_at = now() - make_interval(days => $2) WHERE id = $1`, listing.ID, daysAgo); err != nil {
			t.Fatal(err)
		}
		return listing
	}
	row := func(id uuid.UUID) (description, line1 string, latitude float64, purged bool, photos, guides, bookings, queued int) {
		t.Helper()
		err := admin.QueryRow(ctx, `
			SELECT l.description, coalesce(l.address_line1, 'NULL'), l.latitude, l.purged_at IS NOT NULL,
			       (SELECT count(*) FROM app.listing_photos WHERE listing_id = l.id),
			       (SELECT count(*) FROM app.listing_arrival_guides WHERE listing_id = l.id),
			       (SELECT count(*) FROM app.bookings WHERE listing_id = l.id),
			       (SELECT count(*) FROM app.released_documents r
			        WHERE r.object_key IN (SELECT object_key FROM app.listing_photos WHERE listing_id = l.id)
			           OR r.id IN (SELECT id FROM app.listing_photos WHERE listing_id = l.id))
			FROM app.listings l WHERE l.id = $1`, id).Scan(&description, &line1, &latitude, &purged, &photos, &guides, &bookings, &queued)
		if err != nil {
			t.Fatal(err)
		}
		return
	}

	t.Run("a listing past the wait loses its property details and keeps its bookings", func(t *testing.T) {
		old := removedListing(200)
		if _, err := admin.Exec(ctx, `UPDATE app.listing_photos SET object_key = object_key || '.sized.jpg' WHERE listing_id = $1`, old.ID); err != nil {
			t.Fatal(err)
		}
		exampleKey := "chores/" + old.ID.String() + "/example.jpg"
		plan := `[{"key":"kitchen","amount_cents":5000,"chores":[{"key":"dishes","label":"Dishes","photo_key":"` + exampleKey + `"}]}]`
		if _, err := admin.Exec(ctx, `UPDATE app.listings SET chore_plan = $2::jsonb WHERE id = $1`, old.ID, plan); err != nil {
			t.Fatal(err)
		}
		var photoKeys []string
		rows, err := admin.Query(ctx, `SELECT object_key FROM app.listing_photos WHERE listing_id = $1`, old.ID)
		if err != nil {
			t.Fatal(err)
		}
		photoKeys, err = pgx.CollectRows(rows, pgx.RowTo[string])
		if err != nil || len(photoKeys) == 0 {
			t.Fatalf("photo keys = %v, %v", photoKeys, err)
		}
		purged, err := store.PurgeArchived(ctx, 180, 100)
		if err != nil || purged < 1 {
			t.Fatalf("purged = %d, %v", purged, err)
		}
		description, line1, latitude, done, photos, guides, bookings, _ := row(old.ID)
		if !done || description != "This listing was removed." || line1 != "" || latitude != 33.5 {
			t.Fatalf("listing after purge = %q %q %v purged=%v", description, line1, latitude, done)
		}
		if photos != 0 || guides != 0 {
			t.Fatalf("photos = %d, arrival guides = %d", photos, guides)
		}
		if bookings != 1 {
			t.Fatalf("bookings kept = %d", bookings)
		}
		var queued int
		if err := admin.QueryRow(ctx, `SELECT count(*) FROM app.released_documents WHERE object_key = ANY ($1) AND deleted_at IS NULL`, photoKeys).Scan(&queued); err != nil {
			t.Fatal(err)
		}
		if queued != len(photoKeys) {
			t.Fatalf("photo files queued for deletion = %d of %d", queued, len(photoKeys))
		}
		var cards, examples int
		err = admin.QueryRow(ctx, `
			SELECT count(*) FILTER (WHERE object_key LIKE '%.card.jpg' AND object_key = ANY ($2)),
			       count(*) FILTER (WHERE object_key = $1)
			FROM app.released_documents WHERE deleted_at IS NULL`, exampleKey, cardKeysOf(photoKeys)).Scan(&cards, &examples)
		if err != nil {
			t.Fatal(err)
		}
		if cards != len(photoKeys) || examples != 1 {
			t.Fatalf("card copies queued = %d of %d, chore example photos queued = %d", cards, len(photoKeys), examples)
		}
	})

	t.Run("a listing removed recently is left alone", func(t *testing.T) {
		recent := removedListing(10)
		if _, err := store.PurgeArchived(ctx, 180, 100); err != nil {
			t.Fatal(err)
		}
		_, line1, _, done, photos, guides, _, _ := row(recent.ID)
		if done || line1 == "" || photos == 0 || guides == 0 {
			t.Fatalf("recent listing was touched: purged=%v line1=%q photos=%d guides=%d", done, line1, photos, guides)
		}
	})

	t.Run("an open dispute holds the listing back", func(t *testing.T) {
		held := removedListing(200)
		if _, err := admin.Exec(ctx, `
			INSERT INTO app.payment_disputes (id, stripe_dispute_id, booking_id, status, reason, amount_cents, last_event_at)
			SELECT gen_random_uuid(), 'dp_' || replace(gen_random_uuid()::text, '-', ''), b.id, 'needs_response', 'fraudulent', 5000, now() - interval '300 days'
			FROM app.bookings b WHERE b.listing_id = $1`, held.ID); err != nil {
			t.Fatal(err)
		}
		if _, err := store.PurgeArchived(ctx, 180, 100); err != nil {
			t.Fatal(err)
		}
		if _, _, _, done, _, _, _, _ := row(held.ID); done {
			t.Fatal("a listing with an open dispute was purged")
		}
	})

	t.Run("running again does nothing more", func(t *testing.T) {
		removedListing(200)
		first, err := store.PurgeArchived(ctx, 180, 100)
		if err != nil || first < 1 {
			t.Fatalf("first = %d, %v", first, err)
		}
		again, err := store.PurgeArchived(ctx, 180, 100)
		if err != nil || again != 0 {
			t.Fatalf("second = %d, %v", again, err)
		}
	})
}

func cardKeysOf(storedKeys []string) []string {
	cards := make([]string, 0, len(storedKeys))
	for _, key := range storedKeys {
		card, sized := cardKeyOf(key)
		if sized {
			cards = append(cards, card)
		}
	}
	return cards
}
