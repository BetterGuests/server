package notifications

import (
	"context"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

func TestOnlyThePeopleOnABookingReadItsEmailDetails(t *testing.T) {
	databaseURL, superuserURL := os.Getenv("TEST_DATABASE_URL"), os.Getenv("TEST_SUPERUSER_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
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
	if err := admin.Ping(ctx); err != nil {
		t.Skip("needs the disposable database superuser")
	}

	hostID, guestID := dbtest.SignedUpAccount(t, ctx, pool), dbtest.SignedUpAccount(t, ctx, pool)
	stranger := dbtest.SignedUpAccount(t, ctx, pool)
	street := "9 Booking Way " + dbtest.UniqueStreetCode()
	listing, err := listings.NewListingService(listings.NewPostgresListingStore(pool)).CreateListing(ctx, hostID, listings.CreateListingInput{
		Title: "Booking Mail House", Description: "A complete listing used by the booking email test.",
		Address: listings.Address{Line1: street, City: "Phoenix", CountryCode: "US", Latitude: 33.4, Longitude: -112.1},
		Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		Amenities: []listings.Amenity{listings.WiFi},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := db.WithUserTx(ctx, pool, hostID.String(), func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `UPDATE app.listings SET status = 'published', nightly_price_cents = 10000 WHERE id = $1`, listing.ID)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	bookingID := uuid.New()
	if _, err := admin.Exec(ctx,
		`INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on)
		 VALUES ($1, $2, $3, 'pending', current_date + 30, current_date + 33)`,
		bookingID, listing.ID, guestID); err != nil {
		t.Fatal(err)
	}
	store := NewPostgresNotificationStore(pool)

	if _, found, err := store.EmailBooking(ctx, bookingID, stranger); err != nil || found {
		t.Fatalf("a stranger read the booking: %v %v", found, err)
	}
	waiting, found, err := store.EmailBooking(ctx, bookingID, guestID)
	if err != nil || !found || waiting.IsHost || waiting.AddressLine1 != "" || waiting.NightlyCents != 10000 {
		t.Fatalf("unconfirmed guest: %+v %v %v", waiting, found, err)
	}
	if _, err := admin.Exec(ctx, `UPDATE app.bookings SET status = 'confirmed' WHERE id = $1`, bookingID); err != nil {
		t.Fatal(err)
	}
	confirmed, _, err := store.EmailBooking(ctx, bookingID, guestID)
	if err != nil || confirmed.AddressLine1 != street || confirmed.HasPhoto {
		t.Fatalf("confirmed guest: %+v %v", confirmed, err)
	}
	host, _, err := store.EmailBooking(ctx, bookingID, hostID)
	if err != nil || !host.IsHost {
		t.Fatalf("host: %+v %v", host, err)
	}
}

func TestPicksFollowOnlyOptedInSearches(t *testing.T) {
	databaseURL, superuserURL := os.Getenv("TEST_DATABASE_URL"), os.Getenv("TEST_SUPERUSER_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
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
	if err := admin.Ping(ctx); err != nil {
		t.Skip("needs the disposable database superuser")
	}

	hostID, guestID := dbtest.SignedUpAccount(t, ctx, pool), dbtest.SignedUpAccount(t, ctx, pool)
	city := "Picktown " + dbtest.UniqueStreetCode()
	listing, err := listings.NewListingService(listings.NewPostgresListingStore(pool)).CreateListing(ctx, hostID, listings.CreateListingInput{
		Title: "Picked House", Description: "A complete listing used by the picks email test.",
		Address: listings.Address{Line1: "5 Pick Way " + dbtest.UniqueStreetCode(), City: city, CountryCode: "US", Latitude: 33.4, Longitude: -112.1},
		Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		Amenities: []listings.Amenity{listings.WiFi},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := db.WithUserTx(ctx, pool, hostID.String(), func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `UPDATE app.listings SET status = 'published', nightly_price_cents = 10000 WHERE id = $1`, listing.ID)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	store := NewPostgresNotificationStore(pool)
	mine := func() []Digest {
		if _, err := admin.Exec(ctx, `UPDATE app.member_interests SET seen_at = seen_at - interval '7 hours' WHERE account_id = $1 AND seen_at > now() - interval '1 hour'`, guestID); err != nil {
			t.Fatal(err)
		}
		all, err := store.PicksDue(ctx, 50)
		if err != nil {
			t.Fatal(err)
		}
		var found []Digest
		for _, digest := range all {
			if digest.AccountID == guestID {
				found = append(found, digest)
			}
		}
		return found
	}
	search := func() {
		if err := store.SaveInterest(ctx, guestID, interestSearch, city+", az"); err != nil {
			t.Fatal(err)
		}
	}

	search()
	if due := mine(); len(due) != 0 {
		t.Fatalf("searches are not kept before opting in: %+v", due)
	}
	if err := store.SavePreferences(ctx, guestID, EmailPreferences{Picks: true}); err != nil {
		t.Fatal(err)
	}
	search()
	due := mine()
	if len(due) != 1 || len(due[0].Picks) != 1 || due[0].Picks[0].ListingID != listing.ID {
		t.Fatalf("due = %+v", due)
	}
	if err := store.RecordPicksAttempt(ctx, guestID, true); err != nil {
		t.Fatal(err)
	}
	search()
	if again := mine(); len(again) != 0 {
		t.Fatalf("one picks email a week: %+v", again)
	}
	if found, err := store.Unsubscribe(ctx, due[0].Unsubscribe, categoryPicks); err != nil || !found {
		t.Fatalf("unsubscribe: %v %v", found, err)
	}
	preferences, err := store.Preferences(ctx, guestID)
	var kept int
	if scanErr := admin.QueryRow(ctx, `SELECT count(*) FROM app.member_interests WHERE account_id = $1`, guestID).Scan(&kept); scanErr != nil {
		t.Fatal(scanErr)
	}
	if err != nil || preferences.Picks || kept != 0 {
		t.Fatalf("unsubscribing must stop picks and forget searches: %+v %d %v", preferences, kept, err)
	}

}
