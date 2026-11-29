package testskip

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/google/uuid"
)

func TestTheSwitchIsOffByDefaultAndRefusesLiveMoney(t *testing.T) {
	cases := map[string]struct {
		value, key string
		on         bool
		want       error
	}{
		"unset":               {"", "sk_test_a", false, nil},
		"turned off":          {"false", "sk_test_a", false, nil},
		"off with a live key": {"false", "sk_live_a", false, nil},
		"on with a test key":  {"true", "sk_test_a", true, nil},
		"restricted test key": {"true", "rk_test_a", true, nil},
		"on with a live key":  {"true", "sk_live_a", false, ErrLiveKey},
		"on with no key":      {"true", "", false, ErrLiveKey},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			on, err := Enabled(func(string) string { return test.value }, test.key)
			if on != test.on || !errors.Is(err, test.want) {
				t.Fatalf("Enabled = %v, %v", on, err)
			}
		})
	}
}

func TestCheckoutStaysOpenEvenLateAtNight(t *testing.T) {
	zone := "America/Los_Angeles"
	location, err := time.LoadLocation(zone)
	if err != nil {
		t.Fatal(err)
	}
	move, err := moveTo(StageCheckout, Booking{Nights: 2, TimeZone: zone}, time.Date(2026, 11, 28, 23, 30, 0, 0, location))
	if err != nil {
		t.Fatal(err)
	}
	if move.EndsOn.Format(time.DateOnly) != "2026-11-29" || move.CheckOutTime != "01:30" || move.StartsOn.Format(time.DateOnly) != "2026-11-27" {
		t.Fatalf("move = %+v", move)
	}
}

type storeStub struct {
	booking Booking
	moved   int
}

func (stub *storeStub) Booking(context.Context, uuid.UUID, uuid.UUID) (Booking, error) {
	return stub.booking, nil
}

func (stub *storeStub) Move(context.Context, uuid.UUID, uuid.UUID, Move) error {
	stub.moved++
	return nil
}

type completerStub struct{}

func (completerStub) CompleteFinished(context.Context) (int, error) { return 0, nil }

func TestAnUnpaidBookingCannotSkipAhead(t *testing.T) {
	store := &storeStub{booking: Booking{Status: "pending", Nights: 2, TimeZone: "America/New_York"}}
	err := NewTimeSkipService(store, completerStub{}).Skip(context.Background(), uuid.New(), uuid.New(), StageArrival)
	if !errors.Is(err, ErrStageUnavailable) || store.moved != 0 {
		t.Fatalf("error = %v, moves = %d", err, store.moved)
	}
}
