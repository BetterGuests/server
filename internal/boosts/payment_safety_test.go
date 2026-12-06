package boosts

import (
	"context"
	"fmt"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/hostbilling"
	"github.com/google/uuid"
)

func dueBoost(store *fakeStore, hostID, listingID uuid.UUID, ended time.Duration) Boost {
	boost := Boost{
		ID: uuid.New(), ListingID: listingID, HostID: hostID, TierLevel: 2, Currency: Currency,
		Status: StatusActive, AutoRenew: true, EndsAt: time.Now().Add(-ended), PeriodsPaid: 1,
	}
	store.boosts[boost.ID] = boost
	return boost
}

func TestClosingTheTabStillGivesAPaidBoost(t *testing.T) {
	service, store, charger, hostID, listingID := readySetup()
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := service.Purchase(ctx, hostID, listingID, "featured", true); err != nil {
		t.Fatal(err)
	}
	if len(charger.amounts) != 1 || len(store.boosts) != 1 {
		t.Fatalf("charged %v for %d boosts", charger.amounts, len(store.boosts))
	}
}

func TestARenewalWithAnUnknownOutcomeIsTriedAgainThenEnded(t *testing.T) {
	service, store, charger, hostID, listingID := readySetup()
	charger.chargeErr = fmt.Errorf("%w: timeout", hostbilling.ErrOutcomeUnknown)
	recent := dueBoost(store, hostID, listingID, time.Minute)
	old := dueBoost(store, hostID, uuid.New(), renewalRetryWindow+time.Hour)
	if _, err := service.Renew(context.Background()); err != nil {
		t.Fatal(err)
	}
	if store.boosts[recent.ID].Status != StatusActive {
		t.Fatal("a boost that may be paid for was ended")
	}
	if store.boosts[old.ID].Status != StatusEnded {
		t.Fatal("a renewal was retried after Stripe forgets repeated charges")
	}
}

func TestTwoWorkersRenewOneBoostForOnePeriod(t *testing.T) {
	env := openIntegration(t)
	listingID := env.publishedListing(t, "Renewed")
	store := NewPostgresStore(env.pool)
	boost, err := NewService(store, &fakeCharger{hasCard: true}).Purchase(env.ctx, env.host, listingID, "featured", true)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_, _ = env.admin.Exec(context.Background(), `UPDATE app.listing_boosts SET status = 'ended' WHERE id = $1`, boost.ID)
	})
	for range 2 {
		if err := store.Extend(env.ctx, boost, boost.EndsAt.Add(Period), "pi_renewal"); err != nil {
			t.Fatal(err)
		}
	}
	if err := store.End(env.ctx, boost); err != nil {
		t.Fatal(err)
	}
	got, _, err := store.Get(env.ctx, env.host, boost.ID)
	if err != nil || got.PeriodsPaid != 2 || got.Status != StatusActive {
		t.Fatalf("boost = %+v, %v", got, err)
	}
}
