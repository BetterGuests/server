package boosts

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/hostbilling"
	"github.com/google/uuid"
)

type fakeStore struct {
	state    ListingState
	listErr  error
	boosts   map[uuid.UUID]Boost
	createFn error
}

func newFakeStore() *fakeStore { return &fakeStore{boosts: map[uuid.UUID]Boost{}} }

func (store *fakeStore) Listing(context.Context, uuid.UUID, uuid.UUID) (ListingState, error) {
	return store.state, store.listErr
}

func (store *fakeStore) Create(ctx context.Context, boost Boost) error {
	if ctx.Err() != nil {
		return ctx.Err()
	}
	if store.createFn != nil {
		return store.createFn
	}
	store.boosts[boost.ID] = boost
	return nil
}

func (store *fakeStore) ActiveForHost(_ context.Context, hostID uuid.UUID, now time.Time) ([]Boost, error) {
	var found []Boost
	for _, boost := range store.boosts {
		if boost.HostID == hostID && boost.Status == StatusActive && boost.EndsAt.After(now) {
			found = append(found, boost)
		}
	}
	return found, nil
}

func (store *fakeStore) Get(_ context.Context, _ uuid.UUID, id uuid.UUID) (Boost, bool, error) {
	boost, ok := store.boosts[id]
	return boost, ok, nil
}

func (store *fakeStore) SetAutoRenew(_ context.Context, _, listingID uuid.UUID, autoRenew bool, _ time.Time) (Boost, error) {
	for id, boost := range store.boosts {
		if boost.ListingID == listingID && boost.Status == StatusActive {
			boost.AutoRenew = autoRenew
			store.boosts[id] = boost
			return boost, nil
		}
	}
	return Boost{}, ErrNoBoost
}

func (store *fakeStore) Extend(_ context.Context, seen Boost, endsAt time.Time, intent string) error {
	id := seen.ID
	boost := store.boosts[id]
	if boost.Status != StatusActive || boost.PeriodsPaid != seen.PeriodsPaid {
		return nil
	}
	boost.EndsAt, boost.PaymentIntentID, boost.PeriodsPaid = endsAt, intent, boost.PeriodsPaid+1
	store.boosts[id] = boost
	return nil
}

func (store *fakeStore) End(_ context.Context, seen Boost) error {
	id := seen.ID
	boost := store.boosts[id]
	if boost.PeriodsPaid != seen.PeriodsPaid {
		return nil
	}
	boost.Status = StatusEnded
	store.boosts[id] = boost
	return nil
}

func (store *fakeStore) Due(_ context.Context, _ int) ([]DueBoost, error) {
	var due []DueBoost
	for _, boost := range store.boosts {
		if boost.Status == StatusActive && !boost.EndsAt.After(time.Now()) {
			due = append(due, DueBoost{ID: boost.ID, HostID: boost.HostID})
		}
	}
	return due, nil
}

type fakeCharger struct {
	hasCard   bool
	held      bool
	chargeErr error
	amounts   []int
	refunded  []string
}

func (charger *fakeCharger) ChargeOnce(_ context.Context, charge hostbilling.OneOffCharge) (string, error) {
	if charger.chargeErr != nil {
		return "", charger.chargeErr
	}
	charger.amounts = append(charger.amounts, charge.AmountCents)
	return "pi_" + charge.Reference, nil
}

func (charger *fakeCharger) RefundOnce(_ context.Context, intent, _ string) error {
	charger.refunded = append(charger.refunded, intent)
	return nil
}

func (charger *fakeCharger) HasCard(context.Context, uuid.UUID) (bool, error) {
	return charger.hasCard, nil
}

func (charger *fakeCharger) OnHold(context.Context, uuid.UUID) (bool, error) {
	return charger.held, nil
}

func readySetup() (*Service, *fakeStore, *fakeCharger, uuid.UUID, uuid.UUID) {
	hostID, listingID := uuid.New(), uuid.New()
	store := newFakeStore()
	store.state = ListingState{HostID: hostID, Published: true}
	charger := &fakeCharger{hasCard: true}
	return NewService(store, charger), store, charger, hostID, listingID
}

func TestPurchaseChargesTheTierPriceForThirtyDays(t *testing.T) {
	service, _, charger, hostID, listingID := readySetup()
	boost, err := service.Purchase(context.Background(), hostID, listingID, "featured", true)
	if err != nil {
		t.Fatal(err)
	}
	if len(charger.amounts) != 1 || charger.amounts[0] != 4995 {
		t.Fatalf("amounts = %v, want [4995]", charger.amounts)
	}
	if boost.EndsAt.Sub(boost.StartsAt) != Period || boost.TierLevel != 2 || !boost.AutoRenew {
		t.Fatalf("boost = %+v", boost)
	}
}

func TestPurchaseRefusesUnknownTier(t *testing.T) {
	service, _, charger, hostID, listingID := readySetup()
	if _, err := service.Purchase(context.Background(), hostID, listingID, "gold", true); !errors.Is(err, ErrUnknownTier) {
		t.Fatalf("err = %v", err)
	}
	if len(charger.amounts) != 0 {
		t.Fatal("charged for an unknown tier")
	}
}

func TestPurchaseRefusesAnotherHostsListing(t *testing.T) {
	service, store, charger, _, listingID := readySetup()
	store.state.HostID = uuid.New()
	if _, err := service.Purchase(context.Background(), uuid.New(), listingID, "spotlight", false); !errors.Is(err, ErrNotOwner) {
		t.Fatalf("err = %v", err)
	}
	if len(charger.amounts) != 0 {
		t.Fatal("charged for someone else's listing")
	}
}

func TestPurchaseRefusesUnpublishedListing(t *testing.T) {
	service, store, _, hostID, listingID := readySetup()
	store.state.Published = false
	if _, err := service.Purchase(context.Background(), hostID, listingID, "spotlight", false); !errors.Is(err, ErrNotPublished) {
		t.Fatalf("err = %v", err)
	}
}

func TestPurchaseNeedsACardAndNoFailedPayment(t *testing.T) {
	service, _, charger, hostID, listingID := readySetup()
	charger.hasCard = false
	if _, err := service.Purchase(context.Background(), hostID, listingID, "spotlight", false); !errors.Is(err, ErrNoCard) {
		t.Fatalf("err = %v", err)
	}
	charger.hasCard, charger.held = true, true
	if _, err := service.Purchase(context.Background(), hostID, listingID, "spotlight", false); !errors.Is(err, ErrOnHold) {
		t.Fatalf("err = %v", err)
	}
}

func TestPurchaseTwiceForOneListingChargesOnce(t *testing.T) {
	service, _, charger, hostID, listingID := readySetup()
	if _, err := service.Purchase(context.Background(), hostID, listingID, "spotlight", false); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Purchase(context.Background(), hostID, listingID, "premier", false); !errors.Is(err, ErrAlreadyBoosted) {
		t.Fatalf("err = %v", err)
	}
	if len(charger.amounts) != 1 {
		t.Fatalf("charged %d times", len(charger.amounts))
	}
}

func TestPurchaseRefundsWhenTheBoostCannotBeSaved(t *testing.T) {
	service, store, charger, hostID, listingID := readySetup()
	store.createFn = ErrAlreadyBoosted
	if _, err := service.Purchase(context.Background(), hostID, listingID, "spotlight", false); !errors.Is(err, ErrAlreadyBoosted) {
		t.Fatalf("err = %v", err)
	}
	if len(charger.refunded) != 1 {
		t.Fatalf("refunded = %v", charger.refunded)
	}
}

func TestFailedChargeLeavesNoBoost(t *testing.T) {
	service, store, charger, hostID, listingID := readySetup()
	charger.chargeErr = errors.New("card declined")
	if _, err := service.Purchase(context.Background(), hostID, listingID, "spotlight", false); err == nil {
		t.Fatal("want an error")
	}
	if len(store.boosts) != 0 {
		t.Fatal("saved a boost that was never paid for")
	}
}

func expireBoost(store *fakeStore, boost Boost) {
	boost.EndsAt = time.Now().Add(-time.Minute)
	store.boosts[boost.ID] = boost
}

func TestRenewChargesAgainAndExtendsAnAutoRenewingBoost(t *testing.T) {
	service, store, charger, hostID, listingID := readySetup()
	boost, _ := service.Purchase(context.Background(), hostID, listingID, "spotlight", true)
	expireBoost(store, boost)
	if _, err := service.Renew(context.Background()); err != nil {
		t.Fatal(err)
	}
	renewed := store.boosts[boost.ID]
	if renewed.Status != StatusActive || renewed.PeriodsPaid != 2 || !renewed.EndsAt.After(time.Now()) {
		t.Fatalf("renewed = %+v", renewed)
	}
	if len(charger.amounts) != 2 {
		t.Fatalf("charges = %v", charger.amounts)
	}
}

func TestRenewEndsABoostThatStoppedRenewing(t *testing.T) {
	service, store, charger, hostID, listingID := readySetup()
	boost, _ := service.Purchase(context.Background(), hostID, listingID, "spotlight", false)
	expireBoost(store, boost)
	if _, err := service.Renew(context.Background()); err != nil {
		t.Fatal(err)
	}
	if store.boosts[boost.ID].Status != StatusEnded || len(charger.amounts) != 1 {
		t.Fatalf("boost = %+v charges = %v", store.boosts[boost.ID], charger.amounts)
	}
}

func TestRenewEndsABoostWhenTheCardFails(t *testing.T) {
	service, store, charger, hostID, listingID := readySetup()
	boost, _ := service.Purchase(context.Background(), hostID, listingID, "spotlight", true)
	expireBoost(store, boost)
	charger.chargeErr = errors.New("card declined")
	if _, err := service.Renew(context.Background()); err != nil {
		t.Fatal(err)
	}
	if store.boosts[boost.ID].Status != StatusEnded {
		t.Fatalf("status = %q", store.boosts[boost.ID].Status)
	}
}

func TestNextEndStartsFromNowWhenTheJobWasLate(t *testing.T) {
	now := time.Date(2026, 12, 20, 0, 0, 0, 0, time.UTC)
	late := now.Add(-5 * 24 * time.Hour)
	if got := nextEnd(late, now); !got.Equal(now.Add(Period)) {
		t.Fatalf("late end = %v", got)
	}
	early := now.Add(time.Hour)
	if got := nextEnd(early, now); !got.Equal(early.Add(Period)) {
		t.Fatalf("early end = %v", got)
	}
}

func TestHigherTiersReachMorePages(t *testing.T) {
	want := map[string]int{"spotlight": 2, "featured": 3, "premier": 4}
	for _, tier := range Tiers() {
		if len(tier.Placements) != want[tier.Key] {
			t.Errorf("%s placements = %v", tier.Key, tier.Placements)
		}
	}
}
