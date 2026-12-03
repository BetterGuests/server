package bookings

import (
	"context"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/guesttier"
	"github.com/BetterGuests/BetterGuests-Server/internal/hostdiscounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/BetterGuests/BetterGuests-Server/internal/pricing"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type fixedTier struct{ tier guesttier.Tier }

func (resolver fixedTier) TierOf(context.Context, uuid.UUID) (guesttier.Tier, error) {
	return resolver.tier, nil
}

func TestHostFundedDiscountIsQuotedLockedAndStored(t *testing.T) {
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
		Title: "Discount House", Description: "A complete listing used by the guest discount test.",
		Address: listings.Address{Line1: "12 Discount Way " + dbtest.UniqueStreetCode(), City: "Phoenix", CountryCode: "US", Latitude: 33.4, Longitude: -112.1},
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
	discounts := hostdiscounts.NewHostDiscountService(hostdiscounts.NewPostgresHostDiscountStore(pool), fixedTier{tier: guesttier.Great})
	otherHost := dbtest.SignedUpAccount(t, ctx, pool)

	defaults, err := discounts.Tiers(ctx, hostID)
	if err != nil || defaults.Tiers[2].Percent != 10 {
		t.Fatalf("defaults %+v, error %v", defaults, err)
	}
	if _, err := discounts.SetTiers(ctx, hostID, []hostdiscounts.TierChange{{Tier: "new", Percent: 0}, {Tier: "good", Percent: 5}, {Tier: "great", Percent: 12}, {Tier: "top", Percent: 20}}); err != nil {
		t.Fatal(err)
	}
	saved, err := discounts.Tiers(ctx, hostID)
	if err != nil || saved.Tiers[2].Percent != 12 || saved.Tiers[3].Percent != 20 {
		t.Fatalf("saved %+v, error %v", saved, err)
	}
	otherSettings, err := discounts.Tiers(ctx, otherHost)
	if err != nil || otherSettings.Tiers[2].Percent != 10 {
		t.Fatalf("another host's settings changed: %+v, error %v", otherSettings, err)
	}
	if err := db.WithUserTx(ctx, pool, otherHost.String(), func(tx pgx.Tx) error {
		var visible int
		if err := tx.QueryRow(ctx, `SELECT count(*) FROM app.host_discount_tiers WHERE host_id = $1`, hostID).Scan(&visible); err != nil {
			return err
		}
		if visible != 0 {
			t.Fatalf("another account read %d tier rows directly", visible)
		}
		_, err := tx.Exec(ctx, `UPDATE app.host_discount_tiers SET percent = 0 WHERE host_id = $1`, hostID)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	if err := db.WithUserTx(ctx, pool, otherHost.String(), func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `INSERT INTO app.host_discount_tiers (host_id, tier, percent) VALUES ($1, 'good', 1)`, hostID)
		return err
	}); err == nil {
		t.Fatal("an account wrote another host's tiers")
	}

	day := time.Now().UTC().Truncate(24*time.Hour).AddDate(0, 0, 40)
	stay := pricing.Dates{From: day, To: day.AddDate(0, 0, 3)}
	prices := pricing.NewPricingService(pricing.NewPostgresPricingStore(pool)).WithDiscounts(discounts)
	quote, err := prices.QuoteForGuest(ctx, guestID, listing.ID, stay)
	if err != nil || quote.GuestTier != "great" || quote.DiscountPercent != 12 || quote.StayBeforeDiscountCents != 60000 ||
		quote.DiscountCents != 7200 || quote.StayCents != 52800 || quote.TotalCents != 52800 {
		t.Fatalf("quote %+v, error %v", quote, err)
	}
	plain, err := prices.Quote(ctx, listing.ID, stay)
	if err != nil || plain.DiscountCents != 0 || plain.TotalCents != 60000 || plain.GuestTier != "" {
		t.Fatalf("anonymous quote %+v, error %v", plain, err)
	}

	store := NewPostgresBookingStore(pool)
	service := NewBookingService(store).WithDiscounts(discounts)
	input := CreateBookingInput{ListingID: listing.ID, StartsOn: stay.From, EndsOn: stay.To, ExpectedTotalCents: &quote.TotalCents}
	booking, err := service.CreateBooking(ctx, guestID, input)
	if err != nil {
		t.Fatal(err)
	}
	var percent, cents, stayCents int
	if err := db.WithUserTx(ctx, pool, guestID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT discount_percent, discount_cents, stay_cents FROM app.bookings WHERE id = $1`, booking.ID).Scan(&percent, &cents, &stayCents)
	}); err != nil {
		t.Fatal(err)
	}
	if percent != 12 || cents != 7200 || stayCents != 52800 {
		t.Fatalf("stored %d%% %d cents, stay %d", percent, cents, stayCents)
	}
	detail, err := store.Get(ctx, guestID, booking.ID)
	if err != nil || detail.StayCents != 52800 || detail.TotalCents != 52800 ||
		detail.DiscountPercent != 12 || detail.DiscountCents != 7200 || detail.StayBeforeDiscountCents != 60000 {
		t.Fatalf("detail %+v, error %v", detail, err)
	}
	hostDetail, err := store.Get(ctx, hostID, booking.ID)
	if err != nil || hostDetail.Role != RoleHost || hostDetail.DiscountCents != 7200 || hostDetail.StayBeforeDiscountCents != 60000 {
		t.Fatalf("host detail %+v, error %v", hostDetail, err)
	}
}

func TestTheDatabaseNeverDiscountsAHostsOwnBooking(t *testing.T) {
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
		Title: "Own Discount House", Description: "A complete listing used by the own booking discount test.",
		Address: listings.Address{Line1: "13 Discount Way " + dbtest.UniqueStreetCode(), City: "Phoenix", CountryCode: "US", Latitude: 33.4, Longitude: -112.1},
		Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		Amenities: []listings.Amenity{listings.WiFi},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := listingStore.SetPrice(ctx, hostID.String(), listing.ID, 20000); err != nil {
		t.Fatal(err)
	}
	day := time.Now().UTC().Truncate(24*time.Hour).AddDate(0, 0, 50)
	superuserURL := os.Getenv("TEST_SUPERUSER_DATABASE_URL")
	if superuserURL == "" {
		t.Skip("set TEST_SUPERUSER_DATABASE_URL through go run ./cmd/dev test")
	}
	admin, err := pgxpool.New(ctx, superuserURL)
	if err != nil {
		t.Fatal(err)
	}
	defer admin.Close()
	var percent, cents int
	err = admin.QueryRow(ctx, `
		INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on, created_at, discount_percent)
		VALUES ($1, $2, $3, 'requested', $4, $5, now(), 15)
		RETURNING discount_percent, discount_cents`,
		uuid.New(), listing.ID, hostID, day, day.AddDate(0, 0, 2),
	).Scan(&percent, &cents)
	if err != nil {
		t.Fatal(err)
	}
	if percent != 0 || cents != 0 {
		t.Fatalf("host discounted their own booking: %d%% %d cents", percent, cents)
	}
}
