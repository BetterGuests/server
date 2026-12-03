package hostdiscounts

import (
	"context"
	"errors"
	"reflect"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/guesttier"
	"github.com/google/uuid"
)

type storeStub struct {
	stored    map[guesttier.Tier]int
	replaced  map[guesttier.Tier]int
	host      uuid.UUID
	hostFound bool
	published map[uuid.UUID]uuid.UUID
	err       error
}

func (stub *storeStub) Percents(context.Context, uuid.UUID, uuid.UUID) (map[guesttier.Tier]int, error) {
	return stub.stored, stub.err
}

func (stub *storeStub) Replace(_ context.Context, _ uuid.UUID, percents map[guesttier.Tier]int) error {
	stub.replaced = percents
	return stub.err
}

func (stub *storeStub) ListingHost(context.Context, uuid.UUID, uuid.UUID) (uuid.UUID, bool, error) {
	return stub.host, stub.hostFound, stub.err
}

func (stub *storeStub) PublishedHosts(context.Context, uuid.UUID) (map[uuid.UUID]uuid.UUID, error) {
	return stub.published, stub.err
}

type resolverStub struct {
	tier guesttier.Tier
	err  error
}

func (stub resolverStub) TierOf(context.Context, uuid.UUID) (guesttier.Tier, error) {
	return stub.tier, stub.err
}

func changes(newPercent, good, great, top int) []TierChange {
	return []TierChange{{"new", newPercent}, {"good", good}, {"great", great}, {"top", top}}
}

func TestAHostWithNoRowsGetsTheDefaults(t *testing.T) {
	service := NewHostDiscountService(&storeStub{}, resolverStub{})
	settings, err := service.Tiers(context.Background(), uuid.New())
	if err != nil {
		t.Fatal(err)
	}
	want := Settings{MaxPercent: 20, Tiers: []TierSetting{
		{"new", "New guests", 0}, {"good", "Good guests", 5}, {"great", "Great guests", 10}, {"top", "Top guests", 15},
	}}
	if !reflect.DeepEqual(settings, want) {
		t.Fatalf("got %+v", settings)
	}
}

func TestStoredPercentsOverrideOnlyTheirOwnTier(t *testing.T) {
	service := NewHostDiscountService(&storeStub{stored: map[guesttier.Tier]int{guesttier.Good: 7}}, resolverStub{})
	settings, _ := service.Tiers(context.Background(), uuid.New())
	got := []int{}
	for _, tier := range settings.Tiers {
		got = append(got, tier.Percent)
	}
	if !reflect.DeepEqual(got, []int{0, 7, 10, 15}) {
		t.Fatalf("got %v", got)
	}
}

func TestSettingTiersValidatesBeforeSaving(t *testing.T) {
	cases := []struct {
		name    string
		changes []TierChange
		want    error
	}{
		{"valid", changes(0, 7, 12, 20), nil},
		{"all equal", changes(5, 5, 5, 5), nil},
		{"all zero", changes(0, 0, 0, 0), nil},
		{"missing a tier", changes(0, 5, 10, 15)[:3], ErrInvalidTiers},
		{"an unknown tier", []TierChange{{"new", 0}, {"good", 5}, {"great", 10}, {"vip", 15}}, ErrInvalidTiers},
		{"a repeated tier", []TierChange{{"new", 0}, {"good", 5}, {"good", 10}, {"top", 15}}, ErrInvalidTiers},
		{"no tiers", nil, ErrInvalidTiers},
		{"above the maximum", changes(0, 5, 10, 21), ErrInvalidPercent},
		{"below zero", changes(-1, 5, 10, 15), ErrInvalidPercent},
		{"flat 17 for all four tiers", changes(17, 17, 17, 17), nil},
		{"good below new", changes(5, 3, 10, 15), nil},
		{"top below great", changes(0, 5, 12, 11), nil},
		{"good higher than top", changes(0, 20, 10, 5), nil},
	}
	for _, testCase := range cases {
		store := &storeStub{}
		service := NewHostDiscountService(store, resolverStub{})
		settings, err := service.SetTiers(context.Background(), uuid.New(), testCase.changes)
		if !errors.Is(err, testCase.want) {
			t.Errorf("%s: error %v, want %v", testCase.name, err, testCase.want)
			continue
		}
		if saved := store.replaced != nil; saved != (testCase.want == nil) {
			t.Errorf("%s: saved %v", testCase.name, saved)
		}
		if testCase.want == nil && (len(settings.Tiers) != 4 || settings.MaxPercent != 20) {
			t.Errorf("%s: response %+v", testCase.name, settings)
		}
	}
}

func TestFlatSeventeenIsSavedForEveryTier(t *testing.T) {
	store := &storeStub{}
	service := NewHostDiscountService(store, resolverStub{})
	if _, err := service.SetTiers(context.Background(), uuid.New(), changes(17, 17, 17, 17)); err != nil {
		t.Fatal(err)
	}
	want := map[guesttier.Tier]int{guesttier.New: 17, guesttier.Good: 17, guesttier.Great: 17, guesttier.Top: 17}
	if !reflect.DeepEqual(store.replaced, want) {
		t.Fatalf("saved %v", store.replaced)
	}
}

func TestOutOfOrderPercentsAreSavedAsSent(t *testing.T) {
	store := &storeStub{}
	service := NewHostDiscountService(store, resolverStub{})
	if _, err := service.SetTiers(context.Background(), uuid.New(), changes(9, 20, 2, 0)); err != nil {
		t.Fatal(err)
	}
	want := map[guesttier.Tier]int{guesttier.New: 9, guesttier.Good: 20, guesttier.Great: 2, guesttier.Top: 0}
	if !reflect.DeepEqual(store.replaced, want) {
		t.Fatalf("saved %v", store.replaced)
	}
}

func TestGuestDiscount(t *testing.T) {
	host, guest := uuid.New(), uuid.New()
	cases := []struct {
		name        string
		store       *storeStub
		tier        guesttier.Tier
		wantTier    string
		wantPercent int
	}{
		{"great guest and default host", &storeStub{host: host, hostFound: true}, guesttier.Great, "great", 10},
		{"great guest and a custom host", &storeStub{host: host, hostFound: true, stored: map[guesttier.Tier]int{guesttier.Great: 12}}, guesttier.Great, "great", 12},
		{"new guest", &storeStub{host: host, hostFound: true}, guesttier.New, "new", 0},
		{"the host booking their own place", &storeStub{host: guest, hostFound: true}, guesttier.Top, "top", 0},
		{"listing not found", &storeStub{}, guesttier.Top, "top", 0},
	}
	for _, testCase := range cases {
		service := NewHostDiscountService(testCase.store, resolverStub{tier: testCase.tier})
		tier, percent, err := service.GuestDiscount(context.Background(), guest, uuid.New())
		if err != nil || tier != testCase.wantTier || percent != testCase.wantPercent {
			t.Errorf("%s: got %q %d %v", testCase.name, tier, percent, err)
		}
	}
}

func TestGuestDiscountFailsWhenTheTierCannotBeWorkedOut(t *testing.T) {
	service := NewHostDiscountService(&storeStub{}, resolverStub{err: errors.New("down")})
	if _, _, err := service.GuestDiscount(context.Background(), uuid.New(), uuid.New()); err == nil {
		t.Fatal("expected an error")
	}
}

func TestListingPercentsSkipsOwnListingsAndZeroDiscounts(t *testing.T) {
	guest, host, other := uuid.New(), uuid.New(), uuid.New()
	discounted, ownListing, noDiscount := uuid.New(), uuid.New(), uuid.New()
	store := &storeStub{
		stored:    map[guesttier.Tier]int{guesttier.Great: 12},
		published: map[uuid.UUID]uuid.UUID{discounted: host, ownListing: guest, noDiscount: other},
	}
	service := NewHostDiscountService(store, resolverStub{tier: guesttier.Great})
	percents, err := service.ListingPercents(context.Background(), guest)
	if err != nil {
		t.Fatal(err)
	}
	want := map[uuid.UUID]int{discounted: 12, noDiscount: 12}
	if !reflect.DeepEqual(percents, want) {
		t.Fatalf("got %v", percents)
	}
}

func TestListingPercentsLeavesNewGuestsWithoutDiscounts(t *testing.T) {
	guest, host := uuid.New(), uuid.New()
	store := &storeStub{published: map[uuid.UUID]uuid.UUID{uuid.New(): host}}
	service := NewHostDiscountService(store, resolverStub{tier: guesttier.New})
	percents, err := service.ListingPercents(context.Background(), guest)
	if err != nil {
		t.Fatal(err)
	}
	if len(percents) != 0 {
		t.Fatalf("got %v", percents)
	}
}
