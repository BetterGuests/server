package pricing

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/google/uuid"
)

type storeStub struct {
	Store
	saved bool
}

func (stub *storeStub) TimeZone(context.Context, uuid.UUID, uuid.UUID) (string, error) {
	return "America/Los_Angeles", nil
}

func (stub *storeStub) SetRates(context.Context, uuid.UUID, uuid.UUID, Change) error {
	stub.saved = true
	return nil
}

func (stub *storeStub) Rates(context.Context, uuid.UUID, uuid.UUID, Dates) (Rates, error) {
	return Rates{}, nil
}

func date(day int) time.Time { return time.Date(2026, 6, day, 0, 0, 0, 0, time.UTC) }

func TestOnlySensibleChangesFromTodayAreSaved(t *testing.T) {
	low, fine, none := 99, 100, 0
	cases := map[string]struct {
		change Change
		want   error
	}{
		"today where the place is": {Change{Dates: Dates{date(1), date(2)}, PriceCents: &fine}, nil},
		"yesterday":                {Change{Dates: Dates{date(0), date(2)}, PriceCents: &fine}, ErrPastDates},
		"ends before it starts":    {Change{Dates: Dates{date(5), date(5)}, PriceCents: &fine}, ErrInvalidDates},
		"more than a year at once": {Change{Dates: Dates{date(2), date(2).AddDate(0, 0, 367)}}, ErrRangeTooLong},
		"further than two years":   {Change{Dates: Dates{date(2).AddDate(2, 0, 0), date(3).AddDate(2, 0, 0)}}, ErrRangeTooLong},
		"under a dollar":           {Change{Dates: Dates{date(2), date(3)}, PriceCents: &low}, ErrInvalidPrice},
		"a minimum of zero nights": {Change{Dates: Dates{date(2), date(3)}, MinimumNights: &none}, ErrInvalidMinimum},
	}
	for name, testCase := range cases {
		store := &storeStub{}
		service := NewPricingService(store)
		service.now = func() time.Time { return time.Date(2026, 6, 2, 3, 0, 0, 0, time.UTC) }

		_, err := service.SetRates(context.Background(), uuid.New(), uuid.New(), testCase.change)

		if !errors.Is(err, testCase.want) || store.saved != (testCase.want == nil) {
			t.Errorf("%s: saved %v, error %v", name, store.saved, err)
		}
	}
}

func TestAStayAcrossADaylightSavingChangeCountsEveryNight(t *testing.T) {
	stay, err := parseDates("2026-03-07", "2026-03-10")
	if err != nil || stay.nights() != 3 {
		t.Fatalf("nights %d, error %v", stay.nights(), err)
	}
}
