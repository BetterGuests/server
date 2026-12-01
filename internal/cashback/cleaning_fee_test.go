package cashback

import (
	"context"
	"errors"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/chores"
	"github.com/google/uuid"
)

func TestATripWithACleaningFeeShowsExactSharesWithoutTheCap(t *testing.T) {
	h := newHarness(true)
	h.store.bookingCleaningFee = 20000
	h.store.state.AmountCents = 30000
	h.store.state.CleaningFeeCents = 20000
	trip, err := h.service.Trip(context.Background(), h.guestID, uuid.New())
	if err != nil {
		t.Fatal(err)
	}
	shares, bundles := 0, 0
	for _, bundle := range trip.Bundles {
		bundles += bundle.AmountCents
		for _, task := range bundle.Tasks {
			shares += task.ShareCents
		}
	}
	if shares != 20000 || bundles != 20000 || trip.CapCents != 20000 || trip.CleaningFeeCents != 20000 {
		t.Fatalf("shares %d, bundles %d, money %+v", shares, bundles, trip.Money)
	}
}

func TestTheExpectedRefundNeverExceedsWhatIsLeftAfterOtherRefunds(t *testing.T) {
	plan, err := chores.PlanForTerms(chores.Terms{CleaningFeeCents: 6000})
	if err != nil {
		t.Fatal(err)
	}
	accepted := []Submission{}
	for _, group := range plan {
		for _, chore := range group.Chores {
			accepted = append(accepted, Submission{TaskKey: chore.Key, Status: TaskChecking})
		}
	}
	money := moneyFor(plan, stayEndsOn, Checkout{}, paidStay{cents: 46000, adjustmentCents: 43000, cleaningFeeCents: 6000}, accepted, SettlementState{})
	if money.ExpectedCents != 3000 {
		t.Fatalf("expected = %d, want 3000", money.ExpectedCents)
	}
}

func TestAHostChargingACleaningFeeMustKeepAChore(t *testing.T) {
	h := newHarness(true)
	h.store.listingCleaningFee = 6000
	if _, err := h.service.SaveListingPlan(context.Background(), h.hostID, uuid.New(), chores.Plan{}); !errors.Is(err, ErrInvalidPlan) {
		t.Fatalf("error = %v", err)
	}
	onlyOne := chores.Plan{
		{Key: "kitchen", AmountCents: 5000},
		{Key: "lock_up", AmountCents: 5000, Chores: []chores.Chore{{Key: "take_out_trash", Label: "Take out the trash"}}},
	}
	saved, err := h.service.SaveListingPlan(context.Background(), h.hostID, uuid.New(), onlyOne)
	if err != nil || saved.CleaningFeeCents != 6000 {
		t.Fatalf("saved = %+v, err = %v", saved, err)
	}
}
