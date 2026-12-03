package cashback

import (
	"context"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"
)

// TestCheckoutIsReadInTheListingsTimeZone runs the real SQL: the checkout moment
// comes from the listing's own checkout time and time zone, with daylight saving
// applied by Postgres for the checkout date, and the guest's check-out is read too.
func TestCheckoutIsReadInTheListingsTimeZone(t *testing.T) {
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	superuserURL := os.Getenv("TEST_SUPERUSER_DATABASE_URL")
	if databaseURL == "" || superuserURL == "" {
		t.Skip("set TEST_DATABASE_URL and TEST_SUPERUSER_DATABASE_URL through go run ./cmd/dev test")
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

	hostID, guestID := uuid.New(), uuid.New()
	dbtest.SignUp(t, ctx, pool, hostID, guestID)
	listing, err := listings.NewListingService(listings.NewPostgresListingStore(pool)).CreateListing(ctx, hostID, listings.CreateListingInput{
		Title: "Checkout Clock House", Description: "A listing used to check checkout times across time zones.",
		Address: listings.Address{Line1: "2 Clock Way " + dbtest.UniqueStreetCode(), City: "Gatlinburg", CountryCode: "US", Latitude: 35.71, Longitude: -83.51},
		Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1,
		Amenities: []listings.Amenity{listings.WiFi},
	})
	if err != nil {
		t.Fatal(err)
	}

	store := NewPostgresCashbackStore(pool)

	t.Run("a listing the guest can no longer see still leaves the booking readable", func(t *testing.T) {
		bookingID := uuid.New()
		if _, err := admin.Exec(ctx, `INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on) VALUES ($1,$2,$3,'requested','2026-06-08','2026-06-10')`, bookingID, listing.ID, guestID); err != nil {
			t.Fatal(err)
		}
		state, err := store.BookingState(ctx, guestID, bookingID)
		if err != nil {
			t.Fatalf("draft listing booking: %v", err)
		}
		if !state.Checkout.ScheduledAt.IsZero() {
			t.Fatalf("scheduled = %s for a listing the guest cannot read", state.Checkout.ScheduledAt)
		}
		opens, _ := PhotoWindowFor(state.EndsOn, state.Checkout)
		if want := time.Date(2026, 6, 10, CheckoutHourUTC, 0, 0, 0, time.UTC); !opens.Equal(want) {
			t.Fatalf("fallback opens = %s, want %s", opens, want)
		}
	})
	if _, err := admin.Exec(ctx, `UPDATE app.listings SET status = 'published', nightly_price_cents = 12000 WHERE id = $1`, listing.ID); err != nil {
		t.Fatal(err)
	}
	cases := map[string]struct {
		zone, endsOn string
		want         time.Time
	}{
		"New York, the day daylight saving ends":   {"America/New_York", "2026-11-01", time.Date(2026, 11, 1, 16, 0, 0, 0, time.UTC)},
		"New York, the day daylight saving starts": {"America/New_York", "2026-03-08", time.Date(2026, 3, 8, 15, 0, 0, 0, time.UTC)},
		"Honolulu": {"Pacific/Honolulu", "2026-07-10", time.Date(2026, 7, 10, 21, 0, 0, 0, time.UTC)},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			if _, err := admin.Exec(ctx, `UPDATE app.listings SET time_zone = $2, check_out_time = '11:00' WHERE id = $1`, listing.ID, test.zone); err != nil {
				t.Fatal(err)
			}
			bookingID := uuid.New()
			// Past and DST dates cannot be booked through the app, so the admin writes them.
			if _, err := admin.Exec(ctx, `INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on) VALUES ($1,$2,$3,'requested',$4::date - 2,$4::date)`, bookingID, listing.ID, guestID, test.endsOn); err != nil {
				t.Fatal(err)
			}
			state, err := store.BookingState(ctx, guestID, bookingID)
			if err != nil {
				t.Fatal(err)
			}
			if !state.Checkout.ScheduledAt.Equal(test.want) {
				t.Fatalf("scheduled checkout = %s, want %s", state.Checkout.ScheduledAt.UTC(), test.want)
			}
			if state.Checkout.CheckedOutAt != nil {
				t.Fatalf("checked out = %s before any check-out", state.Checkout.CheckedOutAt)
			}

			left := test.want.Add(-time.Hour)
			if _, err := admin.Exec(ctx, `INSERT INTO app.booking_stays (booking_id, guest_id, checked_in_at, checked_out_at) VALUES ($1, $2, $3, $4)`,
				bookingID, guestID, left.AddDate(0, 0, -2), left); err != nil {
				t.Fatal(err)
			}
			state, err = store.BookingState(ctx, guestID, bookingID)
			if err != nil {
				t.Fatal(err)
			}
			if state.Checkout.CheckedOutAt == nil || !state.Checkout.CheckedOutAt.Equal(left) {
				t.Fatalf("checked out = %v, want %s", state.Checkout.CheckedOutAt, left)
			}
			hostView, err := store.HostBooking(ctx, hostID, bookingID)
			if err != nil {
				t.Fatal(err)
			}
			if !hostView.Checkout.ScheduledAt.Equal(test.want) {
				t.Fatalf("host scheduled checkout = %s, want %s", hostView.Checkout.ScheduledAt.UTC(), test.want)
			}
		})
	}
}
