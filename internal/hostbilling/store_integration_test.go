package hostbilling

import (
	"context"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/jackc/pgx/v5/pgxpool"
)

func TestStoreSavesCustomerOnceAndCardDetails(t *testing.T) {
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
	store := NewPostgresStore(pool)
	if _, err := store.SaveCustomer(ctx, hostID, "cus_test"); err != nil {
		t.Fatal(err)
	}
	if again, err := store.SaveCustomer(ctx, hostID, "cus_other"); err != nil || again.StripeCustomerID != "cus_test" {
		t.Fatalf("second customer save = %+v, %v", again, err)
	}
	card := CardSetup{CustomerID: "cus_test", PaymentMethodID: "pm_1", Card: Card{Brand: "visa", Last4: "4242", ExpMonth: 4, ExpYear: 2031}}
	if err := store.SaveCard(ctx, hostID, card); err != nil {
		t.Fatal(err)
	}
	account, found, err := store.Account(ctx, hostID)
	if err != nil || !found || account.PaymentMethodID != "pm_1" || account.Card.Last4 != "4242" {
		t.Fatalf("account = %+v, %v, %v", account, found, err)
	}

	held, err := store.OnHold(ctx, hostID)
	if err != nil || held {
		t.Fatalf("new host on hold = %v, %v", held, err)
	}
}
