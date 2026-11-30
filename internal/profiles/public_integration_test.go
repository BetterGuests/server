package profiles

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

func TestPublicProfile(t *testing.T) {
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
	admin, err := pgx.Connect(ctx, os.Getenv("TEST_SUPERUSER_DATABASE_URL"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = admin.Close(ctx) }()

	guestID, deletedID := uuid.New(), uuid.New()
	dbtest.SignUp(t, ctx, pool, guestID, deletedID)
	if _, err := admin.Exec(ctx,
		`INSERT INTO app.account_names (account_id, display_name) VALUES ($1, 'Riley'), ($2, 'Gone')`,
		guestID, deletedID); err != nil {
		t.Fatal(err)
	}
	if _, err := admin.Exec(ctx, `INSERT INTO app.account_deletions (account_id) VALUES ($1)`, deletedID); err != nil {
		t.Fatal(err)
	}
	service := NewPublicProfileService(NewPostgresProfileStore(pool), nil)

	t.Run("a signed-out visitor reads a guest with no listings or reviews", func(t *testing.T) {
		found, err := service.Public(ctx, guestID)
		if err != nil {
			t.Fatal(err)
		}
		if found.Name != "Riley" || len(found.ListingIDs) != 0 || found.GuestReviews.Count != 0 {
			t.Fatalf("unexpected profile: %+v", found)
		}
	})

	t.Run("a deleted account has no profile", func(t *testing.T) {
		if _, err := service.Public(ctx, deletedID); !errors.Is(err, ErrProfileNotFound) {
			t.Fatalf("expected profile not found, got %v", err)
		}
	})

	t.Run("an unknown account has no profile", func(t *testing.T) {
		if _, err := service.Public(ctx, uuid.New()); !errors.Is(err, ErrProfileNotFound) {
			t.Fatalf("expected profile not found, got %v", err)
		}
	})
}
