package settlements

import (
	"context"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/fees"
	"github.com/google/uuid"
)

func earningsFor(t *testing.T, enabled bool, earned ...HostStay) []MonthEarned {
	t.Helper()
	stays := &fakeStays{earned: earned}
	service := activityService("", &fakeMoney{}).WithStays(stays)
	service.config.Enabled = enabled
	activity, err := service.Activity(context.Background(), uuid.New())
	if err != nil {
		t.Fatal(err)
	}
	if len(activity.Earnings) != 12 || activity.Earnings[0].Month != "2025-12" || activity.Earnings[11].Month != "2026-11" {
		t.Fatalf("earnings = %+v", activity.Earnings)
	}
	if !stays.from.Equal(time.Date(2025, time.December, 1, 0, 0, 0, 0, time.UTC)) {
		t.Fatalf("asked from %v", stays.from)
	}
	return activity.Earnings
}

func earnedStay(endsOn time.Time) HostStay {
	return HostStay{UnsentStay: unsent("Beach House", endsOn)}
}

func TestRevenueIsSplitIntoTheFeeCashBackAndWhatTheHostKeeps(t *testing.T) {
	sent := earnedStay(day(time.November, 3))
	sent.Due.AmountCents = 20000
	sent.Due.Saved = &Settlement{FeeCents: 1630, CashbackCents: 5000, PayoutCents: 13370}
	sent.Sent = true
	waiting := earnedStay(day(time.November, 20))
	fee := fees.HostShare(10000)

	november := earningsFor(t, true, sent, waiting)[11]

	want := MonthEarned{Month: "2026-11", RevenueCents: 30000, FeeCents: 1630 + fee, CashbackCents: 5000, EarnedCents: 13370 + 10000 - fee}
	if november != want {
		t.Fatalf("november = %+v, want %+v", november, want)
	}
}

func TestARefundedPartOfAStayIsNotRevenue(t *testing.T) {
	stay := earnedStay(day(time.October, 5))
	stay.Due.AdjustmentCents = 4000

	october := earningsFor(t, true, stay)[10]

	if october.RevenueCents != 6000 || october.RevenueCents != october.FeeCents+october.CashbackCents+october.EarnedCents {
		t.Fatalf("october = %+v", october)
	}
}

func TestHeldUnfinishedAndForeignCurrencyStaysEarnNothingYet(t *testing.T) {
	held := earnedStay(day(time.November, 10))
	held.Held = true
	upcoming := earnedStay(day(time.November, 29))
	euros := earnedStay(day(time.November, 11))
	euros.Due.Currency = "eur"
	beforeSettlement := earnedStay(time.Date(2025, time.December, 15, 0, 0, 0, 0, time.UTC))

	for _, month := range earningsFor(t, true, held, upcoming, euros, beforeSettlement) {
		if month.RevenueCents != 0 {
			t.Fatalf("month = %+v", month)
		}
	}
}

func TestSentStaysStillCountWhenSettlementIsSwitchedOff(t *testing.T) {
	sent := earnedStay(day(time.November, 3))
	sent.Due.Saved = &Settlement{FeeCents: 830, PayoutCents: 9170}
	sent.Sent, sent.Held = true, true

	months := earningsFor(t, false, sent, earnedStay(day(time.November, 4)))

	if months[11].RevenueCents != 10000 || months[11].EarnedCents != 9170 {
		t.Fatalf("november = %+v", months[11])
	}
}
