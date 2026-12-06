package hostbilling

import (
	"context"
	"os"
	"slices"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"
)

func TestOnlyOneWorkerCanChargeABooking(t *testing.T) {
	databaseURL, superuserURL := os.Getenv("TEST_DATABASE_URL"), os.Getenv("TEST_SUPERUSER_DATABASE_URL")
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
	hostID := dbtest.SignedUpAccount(t, ctx, pool)
	bookingID := bookingFor(t, ctx, pool, admin, hostID)
	store := NewPostgresStore(pool)
	first := Charge{BookingID: bookingID, HostID: hostID, BaseCents: 40000, AmountCents: 4030, Currency: "usd", Attempts: 1}

	claimAtOnce := func(charge Charge) int64 {
		var won atomic.Int64
		var workers sync.WaitGroup
		for range 8 {
			workers.Go(func() {
				claimed, err := store.ClaimCharge(ctx, charge)
				if err != nil {
					t.Error(err)
				}
				if claimed {
					won.Add(1)
				}
			})
		}
		workers.Wait()
		return won.Load()
	}

	if won := claimAtOnce(first); won != 1 {
		t.Fatalf("%d workers claimed the first charge", won)
	}
	if held, err := store.OnHold(ctx, hostID); err != nil || held {
		t.Fatalf("a running first charge put the host on hold: %v, %v", held, err)
	}
	second := first
	second.Attempts = 2
	if won := claimAtOnce(second); won != 0 {
		t.Fatal("a retry started while the first charge was running")
	}
	if _, err := admin.Exec(ctx, `UPDATE app.host_fee_charges SET claimed_at = now() - interval '6 minutes' WHERE booking_id = $1`, bookingID); err != nil {
		t.Fatal(err)
	}
	if held, err := store.OnHold(ctx, hostID); err != nil || !held {
		t.Fatalf("an abandoned charge did not hold the host: %v, %v", held, err)
	}
	if won := claimAtOnce(second); won != 1 {
		t.Fatalf("%d workers claimed the retry", won)
	}
	stored, _, err := store.Charge(ctx, hostID, bookingID)
	if err != nil {
		t.Fatal(err)
	}
	if reversed, err := store.MarkReversed(ctx, stored); err != nil || !reversed {
		t.Fatalf("reverse = %v, %v", reversed, err)
	}
	second.Status, second.PaymentIntentID = StatusCharged, "pi_late"
	if settled, err := store.SettleCharge(ctx, second); err != nil || settled {
		t.Fatalf("a late charge overwrote the reversal: %v, %v", settled, err)
	}

	if !refundDue(t, ctx, store, bookingID) {
		t.Fatal("a reversed fee was not queued for its refund")
	}
	if err := store.FinishRefund(ctx, stored); err != nil {
		t.Fatal(err)
	}
	if refundDue(t, ctx, store, bookingID) {
		t.Fatal("a finished refund is still queued")
	}

	cancelled := first
	cancelled.BookingID = bookingFor(t, ctx, pool, admin, hostID)
	if _, err := admin.Exec(ctx, `UPDATE app.bookings SET status = 'cancelled' WHERE id = $1`, cancelled.BookingID); err != nil {
		t.Fatal(err)
	}
	if won := claimAtOnce(cancelled); won != 0 {
		t.Fatal("a cancelled stay could still be charged")
	}
}

func refundDue(t *testing.T, ctx context.Context, store *PostgresStore, bookingID uuid.UUID) bool {
	t.Helper()
	due, err := store.DueRefunds(ctx, 1000, 0)
	if err != nil {
		t.Fatal(err)
	}
	return slices.ContainsFunc(due, func(item FailedCharge) bool { return item.BookingID == bookingID })
}

func bookingFor(t *testing.T, ctx context.Context, pool, admin *pgxpool.Pool, hostID uuid.UUID) uuid.UUID {
	t.Helper()
	guestID := dbtest.SignedUpAccount(t, ctx, pool)
	street := dbtest.UniqueStreetCode()
	listing, err := listings.NewListingService(listings.NewPostgresListingStore(pool)).CreateListing(ctx, hostID, listings.CreateListingInput{
		Title: "Fee claims " + street, Description: "A listing used by the host fee integration test.",
		Address: listings.Address{Line1: "Fee Way " + street, City: "Feeville", Region: "Tennessee", CountryCode: "US", Latitude: 35.9, Longitude: -83.6},
		Type:    listings.EntirePlace, PropertyType: listings.Cabin, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 1, Beds: 1, Bathrooms: 1,
		Amenities: []listings.Amenity{listings.WiFi},
	})
	if err != nil {
		t.Fatal(err)
	}
	bookingID := uuid.New()
	if _, err := admin.Exec(ctx, `INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on)
		VALUES ($1, $2, $3, 'confirmed', CURRENT_DATE + 30, CURRENT_DATE + 32)`, bookingID, listing.ID, guestID); err != nil {
		t.Fatal(err)
	}
	return bookingID
}
