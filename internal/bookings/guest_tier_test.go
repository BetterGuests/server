package bookings

import (
	"context"
	"encoding/json"
	"errors"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/guesttier"
	"github.com/google/uuid"
)

type tierStub struct {
	tiers map[uuid.UUID]guesttier.Tier
	err   error
	calls int
}

func (stub *tierStub) TierOf(_ context.Context, guestID uuid.UUID) (guesttier.Tier, error) {
	stub.calls++
	return stub.tiers[guestID], stub.err
}

func discountedDetail(role Role) Detail {
	return Detail{
		Booking:       Booking{ID: uuid.New(), GuestID: uuid.New(), Status: StatusRequested, DiscountPercent: 10},
		HostID:        uuid.New(),
		Role:          role,
		StayCents:     54000,
		DiscountCents: 6000,
	}
}

func TestDetailJSONCarriesTheDiscountFields(t *testing.T) {
	detail := discountedDetail(RoleGuest)
	detail.StayBeforeDiscountCents = detail.StayCents + detail.DiscountCents
	raw, err := json.Marshal(detail)
	if err != nil {
		t.Fatal(err)
	}
	var fields map[string]any
	if err := json.Unmarshal(raw, &fields); err != nil {
		t.Fatal(err)
	}
	want := map[string]float64{"discount_percent": 10, "discount_cents": 6000, "stay_before_discount_cents": 60000, "stay_cents": 54000}
	for name, value := range want {
		if fields[name] != value {
			t.Fatalf("%s = %v, want %v", name, fields[name], value)
		}
	}
	if _, present := fields["guest_tier"]; present {
		t.Fatal("guest_tier is set without a tier")
	}
}

func TestDetailJSONReportsZeroDiscountFields(t *testing.T) {
	raw, err := json.Marshal(Detail{StayCents: 1000})
	if err != nil {
		t.Fatal(err)
	}
	var fields map[string]any
	if err := json.Unmarshal(raw, &fields); err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"discount_percent", "discount_cents", "stay_before_discount_cents"} {
		if _, present := fields[name]; !present {
			t.Fatalf("%s missing", name)
		}
	}
}

func TestHostGetShowsTheGuestTier(t *testing.T) {
	detail := discountedDetail(RoleHost)
	tiers := &tierStub{tiers: map[uuid.UUID]guesttier.Tier{detail.GuestID: guesttier.Great}}
	service := newTestService(&storeStub{}).WithDetails(&detailStub{detail: detail}).WithGuestTiers(tiers)
	got, err := service.Get(context.Background(), detail.HostID, detail.ID)
	if err != nil || got.GuestTier != "great" {
		t.Fatalf("tier %q, error %v", got.GuestTier, err)
	}
}

func TestGuestGetNeverShowsATier(t *testing.T) {
	detail := discountedDetail(RoleGuest)
	tiers := &tierStub{tiers: map[uuid.UUID]guesttier.Tier{detail.GuestID: guesttier.Top}}
	service := newTestService(&storeStub{}).WithDetails(&detailStub{detail: detail}).WithGuestTiers(tiers)
	got, err := service.Get(context.Background(), detail.GuestID, detail.ID)
	if err != nil || got.GuestTier != "" || tiers.calls != 0 {
		t.Fatalf("tier %q, calls %d, error %v", got.GuestTier, tiers.calls, err)
	}
}

func TestGuestListNeverShowsATier(t *testing.T) {
	detail := discountedDetail(RoleGuest)
	tiers := &tierStub{tiers: map[uuid.UUID]guesttier.Tier{detail.GuestID: guesttier.Top}}
	service := newTestService(&storeStub{}).WithDetails(&detailStub{guestList: []Detail{detail}}).WithGuestTiers(tiers)
	got, err := service.ListForGuest(context.Background(), detail.GuestID)
	if err != nil || got[0].GuestTier != "" || tiers.calls != 0 {
		t.Fatalf("tier %q, calls %d, error %v", got[0].GuestTier, tiers.calls, err)
	}
}

func TestHostListsShowTiersAndLookEachGuestUpOnce(t *testing.T) {
	first := discountedDetail(RoleHost)
	second := discountedDetail(RoleHost)
	second.GuestID = first.GuestID
	third := discountedDetail(RoleHost)
	tiers := &tierStub{tiers: map[uuid.UUID]guesttier.Tier{first.GuestID: guesttier.Good, third.GuestID: guesttier.New}}
	stub := &detailStub{hostList: []Detail{first, second, third}}
	service := newTestService(&storeStub{}).WithDetails(stub).WithGuestTiers(tiers)

	for name, list := range map[string]func() ([]Detail, error){
		"bookings": func() ([]Detail, error) { return service.ListForHost(context.Background(), first.HostID) },
		"requests": func() ([]Detail, error) { return service.ListRequestsForHost(context.Background(), first.HostID) },
	} {
		tiers.calls = 0
		got, err := list()
		if err != nil {
			t.Fatal(err)
		}
		if got[0].GuestTier != "good" || got[1].GuestTier != "good" || got[2].GuestTier != "new" {
			t.Fatalf("%s tiers %q %q %q", name, got[0].GuestTier, got[1].GuestTier, got[2].GuestTier)
		}
		if tiers.calls != 2 {
			t.Fatalf("%s looked guests up %d times", name, tiers.calls)
		}
	}
}

func TestHostViewStillLoadsWhenATierCannotBeWorkedOut(t *testing.T) {
	detail := discountedDetail(RoleHost)
	tiers := &tierStub{err: errors.New("down")}
	service := newTestService(&storeStub{}).WithDetails(&detailStub{hostList: []Detail{detail}}).WithGuestTiers(tiers)
	got, err := service.ListRequestsForHost(context.Background(), detail.HostID)
	if err != nil || len(got) != 1 || got[0].GuestTier != "" {
		t.Fatalf("got %+v, error %v", got, err)
	}
}

func TestApproveAnswersTheHostWithATierButNeverTellsTheGuestTheirTier(t *testing.T) {
	service, details, publisher, detail := approvalFixture()
	tiers := &tierStub{tiers: map[uuid.UUID]guesttier.Tier{detail.GuestID: guesttier.Top}}
	service.WithGuestTiers(tiers)
	details.detail.DiscountCents = 100

	approved, err := service.Approve(context.Background(), detail.HostID, detail.ID)
	if err != nil {
		t.Fatal(err)
	}
	if approved.GuestTier != "top" {
		t.Fatalf("host response tier %q", approved.GuestTier)
	}
	for _, event := range publisher.events {
		if published, ok := event.payload.(Detail); ok && published.GuestTier != "" {
			t.Fatalf("guest was sent tier %q", published.GuestTier)
		}
	}
}
