package agentoauth

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
)

func TestCleanupRemovesOnlyOldUnusedApps(t *testing.T) {
	url := os.Getenv("TEST_DATABASE_URL")
	if url == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	pool, err := pgxpool.New(ctx, url)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()

	store := NewPostgresStore(pool)
	client, err := NewService(store).RegisterClient(ctx, "Never used", []string{"https://example.com/callback"})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := store.Cleanup(ctx, time.Now()); err != nil {
		t.Fatal(err)
	}
	if _, err := store.Client(ctx, client.ID); err != nil {
		t.Fatalf("a new app was removed: %v", err)
	}
	if _, err := store.Cleanup(ctx, time.Now().Add(unusedClientKept+time.Hour)); err != nil {
		t.Fatal(err)
	}
	if _, err := store.Client(ctx, client.ID); !errors.Is(err, ErrNotFound) {
		t.Fatalf("an old unused app was kept: %v", err)
	}
}
