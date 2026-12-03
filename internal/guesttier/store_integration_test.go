package guesttier

import (
	"context"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/jackc/pgx/v5/pgxpool"
)

func TestFactsForAnAccountWithNoHistory(t *testing.T) {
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

	guestID := dbtest.SignedUpAccount(t, ctx, pool)
	facts, err := NewPostgresGuestTierStore(pool).Facts(ctx, guestID)
	if err != nil || facts != (Facts{}) {
		t.Fatalf("facts %+v, error %v", facts, err)
	}
	service := NewGuestTierService(NewPostgresGuestTierStore(pool), verifierStub{current: true})
	if tier, err := service.TierOf(ctx, guestID); err != nil || tier != New {
		t.Fatalf("tier %q, error %v", tier, err)
	}
}
