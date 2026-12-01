package reviews

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/BetterGuests/BetterGuests-Server/internal/profiles"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

func TestHostReadsReviewsOfAGuestWhoMessagedThem(t *testing.T) {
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

	pastHostID, askedHostID, strangerID, guestID := uuid.New(), uuid.New(), uuid.New(), uuid.New()
	dbtest.SignUp(t, ctx, pool, pastHostID, askedHostID, strangerID, guestID)
	pastListingID := publishedListing(t, ctx, pool, pastHostID)
	askedListingID := publishedListing(t, ctx, pool, askedHostID)
	bookingID := uuid.New()
	if err := createRequestedBooking(ctx, pool, guestID, pastListingID, bookingID); err != nil {
		t.Fatal(err)
	}
	finishAsAdministrator(t, ctx, bookingID)

	admin, err := pgx.Connect(ctx, os.Getenv("TEST_SUPERUSER_DATABASE_URL"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = admin.Close(ctx) }()
	if _, err := admin.Exec(ctx,
		`INSERT INTO app.guest_reviews (id, booking_id, listing_id, host_id, guest_id, rating, comment, author_name, created_at, published_at)
		 VALUES ($1, $2, $3, $4, $5, 5, 'Left it spotless', 'Pat', now(), now())`,
		uuid.New(), bookingID, pastListingID, pastHostID, guestID); err != nil {
		t.Fatal(err)
	}
	conversationID := uuid.New()
	if _, err := admin.Exec(ctx,
		`INSERT INTO app.conversations (id, listing_id, guest_id, host_id, created_at) VALUES ($1, $2, $3, $4, now())`,
		conversationID, askedListingID, guestID, askedHostID); err != nil {
		t.Fatal(err)
	}

	service := NewReviewService(NewPostgresReviewStore(pool))

	t.Run("a signed-out visitor reads the review on the public profile", func(t *testing.T) {
		profile, err := profiles.NewPublicProfileService(profiles.NewPostgresProfileStore(pool), nil).Public(ctx, guestID)
		if err != nil {
			t.Fatal(err)
		}
		reviews := profile.GuestReviews
		if reviews.Count != 1 || reviews.Average != 5 || len(reviews.Reviews) != 1 || reviews.Reviews[0].AuthorName != "Pat" {
			t.Fatalf("unexpected public reviews: %+v", reviews)
		}
	})

	t.Run("a host with only a conversation sees the published review", func(t *testing.T) {
		found, err := service.AboutConversationGuest(ctx, askedHostID, conversationID)
		if err != nil {
			t.Fatal(err)
		}
		if found.Count != 1 || len(found.Reviews) != 1 || found.Reviews[0].Comment != "Left it spotless" {
			t.Fatalf("unexpected guest reviews: %+v", found)
		}
	})

	t.Run("the guest cannot read it through the host route", func(t *testing.T) {
		if _, err := service.AboutConversationGuest(ctx, guestID, conversationID); !errors.Is(err, ErrConversationNotFound) {
			t.Fatalf("expected conversation not found, got %v", err)
		}
	})

	t.Run("someone outside the conversation is refused", func(t *testing.T) {
		if _, err := service.AboutConversationGuest(ctx, strangerID, conversationID); !errors.Is(err, ErrConversationNotFound) {
			t.Fatalf("expected conversation not found, got %v", err)
		}
		found, err := service.store.AboutGuest(ctx, strangerID, guestID, maxListedReviews)
		if err != nil {
			t.Fatal(err)
		}
		if found.Count != 0 {
			t.Fatalf("a stranger read %d guest reviews", found.Count)
		}
	})
}

func publishedListing(t *testing.T, ctx context.Context, pool *pgxpool.Pool, hostID uuid.UUID) uuid.UUID {
	t.Helper()
	listing, err := listings.NewListingService(listings.NewPostgresListingStore(pool)).CreateListing(ctx, hostID, listings.CreateListingInput{
		Title: "Integration House", Description: "A complete listing used by the integration test.",
		Address: listings.Address{Line1: "1 Test Way " + dbtest.UniqueStreetCode(), City: "Phoenix", CountryCode: "US", Latitude: 33.4, Longitude: -112.1},
		Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		Amenities: []listings.Amenity{listings.WiFi, listings.KitchenAmenity},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := publishListing(ctx, pool, hostID, listing.ID); err != nil {
		t.Fatal(err)
	}
	return listing.ID
}
