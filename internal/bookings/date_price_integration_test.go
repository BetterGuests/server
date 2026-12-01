package bookings

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/BetterGuests/BetterGuests-Server/internal/payments"
	"github.com/BetterGuests/BetterGuests-Server/internal/pricing"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

func TestDatePricesAreQuotedLockedAndCharged(t *testing.T) {
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()

	hostID := dbtest.SignedUpAccount(t, ctx, pool)
	listingStore := listings.NewPostgresListingStore(pool)
	listing, err := listings.NewListingService(listingStore).CreateListing(ctx, hostID, listings.CreateListingInput{
		Title: "Date Price House", Description: "A complete listing used by the date price test.",
		Address: listings.Address{Line1: "11 Date Way " + dbtest.UniqueStreetCode(), City: "Phoenix", CountryCode: "US", Latitude: 33.4, Longitude: -112.1},
		Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		Amenities: []listings.Amenity{listings.WiFi},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := publishListing(ctx, pool, hostID, listing.ID); err != nil {
		t.Fatal(err)
	}
	if err := listingStore.SetPrice(ctx, hostID.String(), listing.ID, 20000); err != nil {
		t.Fatal(err)
	}

	guestID := dbtest.SignedUpAccount(t, ctx, pool)
	prices := pricing.NewPricingService(pricing.NewPostgresPricingStore(pool))
	day := time.Now().UTC().Truncate(24*time.Hour).AddDate(0, 0, 60)
	secondNight := pricing.Dates{From: day.AddDate(0, 0, 1), To: day.AddDate(0, 0, 2)}
	holiday, three := 35000, 3

	if _, err := prices.SetRates(ctx, guestID, listing.ID, pricing.Change{Dates: secondNight, PriceCents: &holiday}); !errors.Is(err, pricing.ErrNotListingOwner) {
		t.Fatalf("a guest changed a price: %v", err)
	}
	err = db.WithUserTx(ctx, pool, guestID.String(), func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `INSERT INTO app.listing_night_rates (listing_id, night, price_cents) VALUES ($1, $2, 100)`, listing.ID, day)
		return err
	})
	if err == nil {
		t.Fatal("the database let a guest write a price")
	}
	if _, err := prices.SetRates(ctx, hostID, listing.ID, pricing.Change{Dates: secondNight, PriceCents: &holiday}); err != nil {
		t.Fatal(err)
	}

	stay := pricing.Dates{From: day, To: day.AddDate(0, 0, 3)}
	quote, err := prices.Quote(ctx, listing.ID, stay)
	if err != nil || quote.StayCents != 75000 || quote.TotalCents != 75000 || len(quote.Nights) != 3 || quote.Nights[1].PriceCents != 35000 {
		t.Fatalf("quote %+v, error %v", quote, err)
	}

	store := NewPostgresBookingStore(pool)
	service := NewBookingService(store)
	request := CreateBookingInput{ListingID: listing.ID, StartsOn: stay.From, EndsOn: stay.To}
	stale := 60000
	request.ExpectedTotalCents = &stale
	var changed *PriceChangedError
	if _, err := service.CreateBooking(ctx, guestID, request); !errors.As(err, &changed) || changed.TotalCents != 75000 {
		t.Fatalf("a stale total was accepted: %v", err)
	}
	request.ExpectedTotalCents = &quote.TotalCents
	booking, err := service.CreateBooking(ctx, guestID, request)
	if err != nil {
		t.Fatal(err)
	}
	later := 90000
	if _, err := prices.SetRates(ctx, hostID, listing.ID, pricing.Change{Dates: secondNight, PriceCents: &later}); err != nil {
		t.Fatal(err)
	}

	locked, err := payments.NewPostgresPaymentStore(pool).QuoteBooking(ctx, guestID, booking.ID)
	if err != nil || locked.StayCents != 75000 {
		t.Fatalf("locked %+v, error %v", locked, err)
	}
	detail, err := store.Get(ctx, guestID, booking.ID)
	if err != nil || detail.StayCents != 75000 || detail.TotalCents != 75000 {
		t.Fatalf("detail %+v, error %v", detail, err)
	}

	paymentStore := payments.NewPostgresPaymentStore(pool)
	payment := payments.Payment{
		ID: uuid.New(), BookingID: booking.ID, GuestID: guestID, HostID: hostID,
		StripePaymentIntentID: "pi_" + uuid.NewString(), AmountCents: 60000, Currency: "usd",
		Status: payments.StatusPending, CreatedAt: time.Now(), UpdatedAt: time.Now(),
	}
	if err := paymentStore.CreatePayment(ctx, payment); err == nil {
		t.Fatal("a payment for the flat price was accepted")
	}
	payment.AmountCents = 75000
	if err := paymentStore.CreatePayment(ctx, payment); err != nil {
		t.Fatal(err)
	}

	arrival := day.AddDate(0, 0, 10)
	if _, err := prices.SetRates(ctx, hostID, listing.ID, pricing.Change{Dates: pricing.Dates{From: arrival, To: arrival.AddDate(0, 0, 1)}, MinimumNights: &three}); err != nil {
		t.Fatal(err)
	}
	other := dbtest.SignedUpAccount(t, ctx, pool)
	short := CreateBookingInput{ListingID: listing.ID, StartsOn: arrival, EndsOn: arrival.AddDate(0, 0, 2)}
	if _, err := service.CreateBooking(ctx, other, short); !errors.Is(err, ErrStayTooShort) {
		t.Fatalf("the arrival date minimum was ignored: %v", err)
	}

	cleared, err := prices.SetRates(ctx, hostID, listing.ID, pricing.Change{Dates: pricing.Dates{From: day, To: arrival.AddDate(0, 0, 1)}})
	if err != nil || len(cleared.Rates) != 0 || cleared.BasePriceCents != 20000 {
		t.Fatalf("cleared %+v, error %v", cleared, err)
	}
}
