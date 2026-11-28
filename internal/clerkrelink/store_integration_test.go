package clerkrelink

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"
)

func testPool(t *testing.T, ctx context.Context, variable string) *pgxpool.Pool {
	t.Helper()
	databaseURL := os.Getenv(variable)
	if databaseURL == "" {
		t.Skip("set " + variable + " through go run ./cmd/dev test")
	}
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(pool.Close)
	return pool
}

func TestTheDatabaseAdminRelinksAnAccountOnce(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	app := testPool(t, ctx, "TEST_DATABASE_URL")
	admin := testPool(t, ctx, "TEST_SUPERUSER_DATABASE_URL")

	original := "user_sandbox_" + uuid.NewString()
	accountID := accounts.DeterministicID(original)
	if err := accounts.NewPostgresAccountStore(app).Ensure(ctx, accounts.Account{ID: accountID, ClerkUserID: original}); err != nil {
		t.Fatal(err)
	}
	moved := []Link{{OriginalClerkUserID: original, ClerkUserID: "user_live_" + uuid.NewString()}}
	store := NewPostgresRelinkStore(admin)

	for attempt, want := range []int{1, 0} {
		changed, err := store.Relink(ctx, moved)
		if err != nil {
			t.Fatal(err)
		}
		if changed != want {
			t.Fatalf("attempt %d changed %d rows, want %d", attempt, changed, want)
		}
	}

	found, err := store.Accounts(ctx, moved)
	if err != nil {
		t.Fatal(err)
	}
	if len(found) != 1 || found[0] != (StoredAccount{ID: accountID, ClerkUserID: moved[0].ClerkUserID}) {
		t.Fatalf("found %+v", found)
	}
}

func TestARoleBoundByRowSecurityIsRefusedInsteadOfSeeingNothing(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	store := NewPostgresRelinkStore(testPool(t, ctx, "TEST_DATABASE_URL"))

	if _, err := store.Accounts(ctx, []Link{{OriginalClerkUserID: "user_a", ClerkUserID: "user_b"}}); !errors.Is(err, ErrNotDatabaseAdmin) {
		t.Fatalf("expected ErrNotDatabaseAdmin, got %v", err)
	}
}
