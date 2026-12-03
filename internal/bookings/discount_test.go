package bookings

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/google/uuid"
)

type discountsStub struct {
	percent int
	err     error
}

func (stub discountsStub) PercentFor(context.Context, uuid.UUID, uuid.UUID) (int, error) {
	return stub.percent, stub.err
}

func discountedInput() CreateBookingInput {
	return CreateBookingInput{
		ListingID: uuid.New(),
		StartsOn:  time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC),
		EndsOn:    time.Date(2026, 6, 12, 0, 0, 0, 0, time.UTC),
	}
}

func TestCreateBookingCarriesTheGuestDiscountToTheStore(t *testing.T) {
	store := &storeStub{timeZone: "UTC", minimumNights: 1}
	service := newTestService(store).WithDiscounts(discountsStub{percent: 10})
	if _, err := service.CreateBooking(context.Background(), uuid.New(), discountedInput()); err != nil {
		t.Fatal(err)
	}
	if store.created.DiscountPercent != 10 {
		t.Fatalf("discount percent %d", store.created.DiscountPercent)
	}
}

func TestCreateBookingWithoutDiscountsStoresNone(t *testing.T) {
	store := &storeStub{timeZone: "UTC", minimumNights: 1}
	if _, err := newTestService(store).CreateBooking(context.Background(), uuid.New(), discountedInput()); err != nil {
		t.Fatal(err)
	}
	if store.created.DiscountPercent != 0 {
		t.Fatalf("discount percent %d", store.created.DiscountPercent)
	}
}

func TestCreateBookingStopsWhenTheDiscountCannotBeWorkedOut(t *testing.T) {
	store := &storeStub{timeZone: "UTC", minimumNights: 1}
	service := newTestService(store).WithDiscounts(discountsStub{err: errors.New("down")})
	if _, err := service.CreateBooking(context.Background(), uuid.New(), discountedInput()); err == nil {
		t.Fatal("expected an error")
	}
	if store.created.GuestID != uuid.Nil {
		t.Fatal("a booking was stored")
	}
}
