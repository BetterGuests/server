package settlements

import (
	"context"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/fees"
	"github.com/google/uuid"
)

func stayPayoutFor(t *testing.T, accountID string, stay *HostStay) *StayPayout {
	t.Helper()
	service := activityService(accountID, &fakeMoney{}).WithStays(&fakeStays{host: stay})
	payout, err := service.StayPayout(context.Background(), uuid.New(), uuid.New())
	if err != nil {
		t.Fatal(err)
	}
	return payout
}

func hostStay(endsOn time.Time) *HostStay {
	return &HostStay{UnsentStay: unsent("Beach House", endsOn)}
}

func assertAddsUp(t *testing.T, payout *StayPayout) {
	t.Helper()
	if payout.StayCents-payout.RefundedCents-payout.FeeCents-payout.CashbackCents != payout.PayoutCents {
		t.Fatalf("lines do not add up: %+v", payout)
	}
}

func TestAStayWithoutAPaidBookingHasNoPayout(t *testing.T) {
	if payout := stayPayoutFor(t, "", nil); payout != nil {
		t.Fatalf("payout = %+v", payout)
	}
}

func TestAnUpcomingStayShowsTheFeeBeingTakenFromTheEstimate(t *testing.T) {
	payout := stayPayoutFor(t, "", hostStay(day(time.December, 20)))
	fee := fees.HostShare(10000)
	if payout == nil || payout.State != StayUpcoming || payout.StayCents != 10000 || payout.FeeCents != fee || payout.PayoutCents != 10000-fee || payout.ReviewEndsOn != "2026-12-23" {
		t.Fatalf("payout = %+v", payout)
	}
	assertAddsUp(t, payout)
}

func TestACheckedOutStayStaysInReviewUntilPhotoReviewCloses(t *testing.T) {
	if payout := stayPayoutFor(t, "", hostStay(day(time.November, 27))); payout.State != StayInReview {
		t.Fatalf("payout = %+v", payout)
	}
}

func TestAClosedStayWaitsForSetupUntilTheHostCanBePaid(t *testing.T) {
	if payout := stayPayoutFor(t, "", hostStay(day(time.November, 10))); payout.State != StayAwaitingSetup {
		t.Fatalf("without an account = %+v", payout)
	}
	service := activityService("acct_host", &fakeMoney{}).WithStays(&fakeStays{host: hostStay(day(time.November, 10))})
	service.onboarder = &fakeOnboarder{active: true}
	payout, err := service.StayPayout(context.Background(), uuid.New(), uuid.New())
	if err != nil || payout.State != StaySending {
		t.Fatalf("ready = %+v, err = %v", payout, err)
	}
}

func TestAHeldStayIsShownOnHold(t *testing.T) {
	stay := hostStay(day(time.November, 10))
	stay.Held = true
	if payout := stayPayoutFor(t, "", stay); payout.State != StayOnHold {
		t.Fatalf("payout = %+v", payout)
	}
}

func TestASentStayShowsTheSavedAmountsEvenWhenItIsLaterHeld(t *testing.T) {
	stay := hostStay(day(time.November, 10))
	stay.Due.AmountCents = 20000
	stay.Due.Saved = &Settlement{FeeCents: 1630, CashbackCents: 5000, PayoutCents: 13370}
	stay.Sent, stay.Held = true, true
	payout := stayPayoutFor(t, "", stay)
	if payout.State != StaySent || payout.StayCents != 20000 || payout.FeeCents != 1630 || payout.CashbackCents != 5000 || payout.RefundedCents != 0 || payout.PayoutCents != 13370 {
		t.Fatalf("payout = %+v", payout)
	}
	assertAddsUp(t, payout)
}

func TestARefundIsItsOwnSubtraction(t *testing.T) {
	stay := hostStay(day(time.November, 10))
	stay.Due.AdjustmentCents = 4000
	payout := stayPayoutFor(t, "", stay)
	if payout.RefundedCents != 4000 || payout.FeeCents != fees.HostShare(6000) {
		t.Fatalf("payout = %+v", payout)
	}
	assertAddsUp(t, payout)
}

func TestAnOlderGuestFeeIsNotPartOfTheStayPrice(t *testing.T) {
	stay := hostStay(day(time.November, 10))
	stay.Due.AmountCents, stay.Due.GuestFeeCents = 10500, 500
	payout := stayPayoutFor(t, "", stay)
	if payout.StayCents != 10000 || payout.RefundedCents != 0 {
		t.Fatalf("payout = %+v", payout)
	}
	assertAddsUp(t, payout)
}

func TestCashBackPaidBeforeAFullRefundNeverMakesTheLinesNegative(t *testing.T) {
	stay := hostStay(day(time.November, 10))
	stay.Due.AdjustmentCents, stay.Due.EarlierRefundCents = 10000, 2000
	payout := stayPayoutFor(t, "", stay)
	if payout.PayoutCents != 0 || payout.RefundedCents < 0 || payout.CashbackCents < 0 {
		t.Fatalf("payout = %+v", payout)
	}
	assertAddsUp(t, payout)
}

func TestAnUnsentStayThatWillNeverBeSettledShowsNothing(t *testing.T) {
	beforeStart := hostStay(time.Date(2025, time.December, 1, 0, 0, 0, 0, time.UTC))
	if payout := stayPayoutFor(t, "", beforeStart); payout != nil {
		t.Fatalf("before the start date = %+v", payout)
	}
	service := activityService("", &fakeMoney{}).WithStays(&fakeStays{host: hostStay(day(time.November, 10))})
	service.config.Enabled = false
	payout, err := service.StayPayout(context.Background(), uuid.New(), uuid.New())
	if err != nil || payout != nil {
		t.Fatalf("with settlement off = %+v, err = %v", payout, err)
	}
}
