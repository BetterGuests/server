package testskip_test

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/bookings"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/BetterGuests/BetterGuests-Server/internal/stays"
	"github.com/BetterGuests/BetterGuests-Server/internal/testskip"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

func TestOnlyABookingBetweenTwoAdminsCanBeSkippedAhead(t *testing.T) {
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 40*time.Second)
	t.Cleanup(cancel)
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(pool.Close)
	superuser, err := pgx.Connect(ctx, os.Getenv("TEST_SUPERUSER_DATABASE_URL"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = superuser.Close(context.Background()) })
	run := func(statement string, args ...any) {
		t.Helper()
		if _, err := superuser.Exec(ctx, statement, args...); err != nil {
			t.Fatal(err)
		}
	}
	makeAdmin := func(account uuid.UUID) {
		run(`INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)`, account, account.String()+"@example.test")
		t.Cleanup(func() {
			_, _ = superuser.Exec(context.Background(), `DELETE FROM app.admin_accounts WHERE account_id = $1`, account)
		})
	}

	host, guest, outsider := dbtest.SignedUpAccount(t, ctx, pool), dbtest.SignedUpAccount(t, ctx, pool), dbtest.SignedUpAccount(t, ctx, pool)
	listing, err := listings.NewListingService(listings.NewPostgresListingStore(pool)).CreateListing(ctx, host, listings.CreateListingInput{
		Title: "Skip House", Description: "A complete listing used by the time skip integration test.",
		Address: listings.Address{Line1: "1 Skip Way " + uuid.NewString(), City: "Phoenix", CountryCode: "US", Latitude: 33.4, Longitude: -112.1},
		Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		Amenities: []listings.Amenity{listings.WiFi},
	})
	if err != nil {
		t.Fatal(err)
	}
	run(`UPDATE app.listings SET status = 'published', host_name = 'Hana Host' WHERE id = $1`, listing.ID)
	starts := time.Now().UTC().AddDate(0, 0, 20)
	booking, err := bookings.NewBookingService(bookings.NewPostgresBookingStore(pool)).CreateBooking(ctx, guest, bookings.CreateBookingInput{
		ListingID: listing.ID, StartsOn: starts, EndsOn: starts.AddDate(0, 0, 2),
	})
	if err != nil {
		t.Fatal(err)
	}
	run(`UPDATE app.bookings SET status = 'confirmed' WHERE id = $1`, booking.ID)

	stayService := stays.NewStayService(stays.NewPostgresStayStore(pool), stays.NewPostgresStayStore(pool))
	service := testskip.NewTimeSkipService(testskip.NewPostgresTimeSkipStore(pool), stayService)
	refused := func(actor uuid.UUID, why string) {
		t.Helper()
		if err := service.Skip(ctx, actor, booking.ID, testskip.StageArrival); !errors.Is(err, testskip.ErrNotTestBooking) {
			t.Fatalf("%s: %v", why, err)
		}
	}

	makeAdmin(host)
	refused(host, "the guest is a real member")
	refused(guest, "the caller is not an admin")
	makeAdmin(guest)
	makeAdmin(outsider)
	refused(outsider, "an admin who is not on the booking")

	for _, step := range []struct {
		stage testskip.Stage
		phase stays.Phase
	}{
		{testskip.StageArrival, stays.PhaseCheckInOpen},
		{testskip.StageCheckout, stays.PhaseCheckInOpen},
		{testskip.StageReviews, stays.PhaseCompleted},
		{testskip.StagePayout, stays.PhaseCompleted},
	} {
		if err := service.Skip(ctx, guest, booking.ID, step.stage); err != nil {
			t.Fatalf("skip to %s: %v", step.stage, err)
		}
		view, err := stayService.Stay(ctx, guest, booking.ID)
		if err != nil || view.Phase != step.phase {
			t.Fatalf("after %s: phase %s, %v", step.stage, view.Phase, err)
		}
	}
}
