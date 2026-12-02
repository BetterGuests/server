package accounts

import (
	"context"
	"errors"
	"os"
	"sync"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"
)

const (
	parallelNewUsers    = 25
	requestsPerNewUser  = 16
	provisioningTimeout = 60 * time.Second
)

func openProvisioningPool(t *testing.T) (context.Context, *pgxpool.Pool) {
	t.Helper()
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), provisioningTimeout)
	t.Cleanup(cancel)

	config, err := pgxpool.ParseConfig(databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	config.MaxConns = requestsPerNewUser
	pool, err := pgxpool.NewWithConfig(ctx, config)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(pool.Close)
	return ctx, pool
}

func TestParallelFirstRequestsForANewUserAllSucceed(t *testing.T) {
	ctx, pool := openProvisioningPool(t)
	service := NewAccountService(NewPostgresAccountStore(pool))

	for range parallelNewUsers {
		identity := Identity{ClerkUserID: "clerk-" + uuid.NewString()}
		start := make(chan struct{})
		failures := make(chan error, requestsPerNewUser)
		var requests sync.WaitGroup
		for range requestsPerNewUser {
			requests.Go(func() {
				<-start
				accountID, err := service.EnsureAccount(ctx, identity)
				if err == nil && accountID != DeterministicID(identity.ClerkUserID) {
					t.Errorf("provisioned account %s for %s", accountID, identity.ClerkUserID)
				}
				failures <- err
			})
		}
		close(start)
		requests.Wait()
		close(failures)
		for err := range failures {
			if err != nil {
				t.Fatalf("a parallel first request failed: %v", err)
			}
		}
	}
}

func TestEnsureRefusesASignUpHeldByAnotherAccount(t *testing.T) {
	ctx, pool := openProvisioningPool(t)
	store := NewPostgresAccountStore(pool)
	clerkUserID := "clerk-" + uuid.NewString()

	if err := store.Ensure(ctx, Account{ID: uuid.New(), ClerkUserID: clerkUserID}); err != nil {
		t.Fatal(err)
	}
	err := store.Ensure(ctx, Account{ID: uuid.New(), ClerkUserID: clerkUserID})
	if !errors.Is(err, ErrSignUpTaken) {
		t.Fatalf("expected ErrSignUpTaken, got %v", err)
	}
}
