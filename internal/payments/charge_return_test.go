package payments

import (
	"context"
	"errors"
	"testing"

	"github.com/google/uuid"
)

func succeededEvent() Event {
	return Event{ID: "evt_1", Type: EventSucceeded, IntentID: "pi_paid", GuestID: uuid.New(), BookingID: uuid.New()}
}

func TestAChargeTheBookingCannotAccountForIsReturned(t *testing.T) {
	tests := []struct {
		name     string
		store    *fakeStore
		returned bool
	}{
		{name: "a second charge on a replaced payment", store: &fakeStore{applyErr: ErrPaymentNotFound, hasPayment: true, existing: Payment{StripePaymentIntentID: "pi_current"}}, returned: true},
		{name: "a booking unknown here, as with a shared sandbox", store: &fakeStore{applyErr: ErrPaymentNotFound}},
		{name: "the booking's own payment", store: &fakeStore{applyErr: ErrPaymentNotFound, hasPayment: true, existing: Payment{StripePaymentIntentID: "pi_paid"}}},
		{name: "a charge on a cancelled booking", store: &fakeStore{stranded: true}, returned: true},
		{name: "a charge on a live booking", store: &fakeStore{}},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			test.store.quote = pricedQuote()
			controller := &controllerStub{}
			service := newService(test.store, &fakeIntents{}, fakeParser{event: succeededEvent()}).WithController(controller)

			if err := service.HandleWebhook(context.Background(), "sig", nil); err != nil {
				t.Fatal(err)
			}
			if (len(controller.returned) == 1) != test.returned {
				t.Fatalf("returned = %v", controller.returned)
			}
		})
	}
}

func TestAFailedReturnMakesStripeSendTheEventAgain(t *testing.T) {
	for name, store := range map[string]*fakeStore{
		"replaced payment":  {applyErr: ErrPaymentNotFound, hasPayment: true, existing: Payment{StripePaymentIntentID: "pi_current"}},
		"cancelled booking": {stranded: true},
	} {
		down := errors.New("stripe down")
		store.quote = pricedQuote()
		service := newService(store, &fakeIntents{}, fakeParser{event: succeededEvent()}).WithController(&controllerStub{returnErr: down})

		if err := service.HandleWebhook(context.Background(), "sig", nil); !errors.Is(err, down) {
			t.Fatalf("%s: error = %v", name, err)
		}
	}
}

func TestARecheckReturnsAChargeOnABookingCancelledMeanwhile(t *testing.T) {
	store := &fakeStore{quote: pricedQuote(), stranded: true, unconfirmed: []UnconfirmedPayment{{BookingID: uuid.New(), GuestID: uuid.New(), IntentID: "pi_paid", Status: StatusPending}}}
	controller := &controllerStub{earlier: IntentState{Status: StatusSucceeded}}

	if _, err := newService(store, &fakeIntents{}, fakeParser{}).WithController(controller).RecheckUnconfirmed(context.Background()); err != nil {
		t.Fatal(err)
	}
	if len(controller.returned) != 1 {
		t.Fatalf("returned = %v", controller.returned)
	}
}

func TestCheckoutOnABookingCancelledMidwayLeavesNothingPayable(t *testing.T) {
	store := &fakeStore{quote: pricedQuote(), laterStatus: "cancelled"}
	controller := &controllerStub{}

	result, err := newService(store, &fakeIntents{}, fakeParser{}).WithController(controller).StartCheckout(context.Background(), uuid.New(), store.quote.BookingID)

	if !errors.Is(err, ErrBookingNotPayable) || result.ClientSecret != "" || len(controller.canceled) != 1 {
		t.Fatalf("result = %+v, canceled = %v, error = %v", result, controller.canceled, err)
	}
}

func TestCheckoutThatLosesToAFinishedPaymentLeavesNothingPayable(t *testing.T) {
	store := &fakeStore{quote: pricedQuote(), createErr: ErrAlreadyPaid}
	controller := &controllerStub{}

	result, err := newService(store, &fakeIntents{}, fakeParser{}).WithController(controller).StartCheckout(context.Background(), uuid.New(), store.quote.BookingID)

	if !errors.Is(err, ErrAlreadyPaid) || result.ClientSecret != "" || len(controller.canceled) != 1 {
		t.Fatalf("result = %+v, canceled = %v, error = %v", result, controller.canceled, err)
	}
}

func TestAPaymentThatCouldNotBeRecordedIsKeptForTheRetry(t *testing.T) {
	store := &fakeStore{quote: pricedQuote(), createErr: errors.New("database down")}
	controller := &controllerStub{}

	_, err := newService(store, &fakeIntents{}, fakeParser{}).WithController(controller).StartCheckout(context.Background(), uuid.New(), store.quote.BookingID)

	if err == nil || len(controller.canceled) != 0 {
		t.Fatalf("canceled = %v, error = %v", controller.canceled, err)
	}
}
