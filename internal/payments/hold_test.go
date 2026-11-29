package payments

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/google/uuid"
)

type controllerStub struct {
	captured     []string
	canceled     []string
	err          error
	captureState Status
	earlier      IntentState
	missing      bool
	returned     []string
	returnErr    error
}

func (stub *controllerStub) ReturnCharge(_ context.Context, intentID string, _ uuid.UUID) error {
	stub.returned = append(stub.returned, intentID)
	return stub.returnErr
}

func (stub *controllerStub) Lookup(context.Context, string) (IntentState, bool, error) {
	return stub.earlier, !stub.missing, stub.err
}

func (stub *controllerStub) Capture(_ context.Context, intentID string) (Status, error) {
	stub.captured = append(stub.captured, intentID)
	return stub.captureState, stub.err
}

func (stub *controllerStub) Cancel(_ context.Context, intentID string) error {
	stub.canceled = append(stub.canceled, intentID)
	return stub.err
}

type publishedEvent struct {
	userID  uuid.UUID
	kind    string
	payload any
}

type publisherStub struct{ events []publishedEvent }

func (stub *publisherStub) Publish(userID uuid.UUID, kind string, payload any) {
	stub.events = append(stub.events, publishedEvent{userID, kind, payload})
}

func TestCheckoutRefusesStaysThatCanNoLongerHappen(t *testing.T) {
	cases := map[string]struct {
		status  string
		daysAgo int
		refused bool
	}{
		"a request whose check-in date passed": {"requested", 2, true},
		"an approved stay already over":        {"pending", 10, true},
		"an approved stay still running":       {"pending", 2, false},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			store := &fakeStore{quote: pricedQuote()}
			store.quote.BookingStatus = test.status
			store.quote.StartsOn = time.Now().AddDate(0, 0, -test.daysAgo)
			intents := &fakeIntents{}

			_, err := newService(store, intents, fakeParser{}).StartCheckout(context.Background(), uuid.New(), store.quote.BookingID)
			if errors.Is(err, ErrBookingNotPayable) != test.refused || (len(intents.params) == 0) != test.refused {
				t.Fatalf("refused=%v err=%v intents=%+v", test.refused, err, intents.params)
			}
		})
	}
}

func TestCheckoutHoldClosesAtTheListingsMidnight(t *testing.T) {
	cases := map[string]struct {
		timeZone string
		now      time.Time
		refused  bool
	}{
		"Pacific last minute": {"America/Los_Angeles", time.Date(2026, 6, 11, 6, 59, 0, 0, time.UTC), false},
		"Pacific midnight":    {"America/Los_Angeles", time.Date(2026, 6, 11, 7, 0, 0, 0, time.UTC), true},
		"Eastern midnight":    {"America/New_York", time.Date(2026, 6, 11, 4, 0, 0, 0, time.UTC), true},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			store := &fakeStore{quote: pricedQuote()}
			store.quote.BookingStatus = "requested"
			store.quote.StartsOn = time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC)
			store.quote.TimeZone = test.timeZone
			service := newService(store, &fakeIntents{}, fakeParser{})
			service.now = func() time.Time { return test.now }

			_, err := service.StartCheckout(context.Background(), uuid.New(), store.quote.BookingID)
			if errors.Is(err, ErrBookingNotPayable) != test.refused || (!test.refused && err != nil) {
				t.Fatalf("refused=%v err=%v", test.refused, err)
			}
		})
	}
}

func TestRequestedBookingCheckoutOnlyHoldsTheCard(t *testing.T) {
	quote := pricedQuote()
	quote.BookingStatus = "requested"
	store := &fakeStore{quote: quote}
	intents := &fakeIntents{}

	if _, err := newService(store, intents, fakeParser{}).StartCheckout(context.Background(), uuid.New(), quote.BookingID); err != nil {
		t.Fatal(err)
	}
	if len(intents.params) != 1 || !intents.params[0].ManualCapture {
		t.Fatalf("a requested booking must be authorized now and captured later: %+v", intents.params)
	}
}

func TestApprovedBookingCheckoutChargesImmediately(t *testing.T) {
	store := &fakeStore{quote: pricedQuote()}
	intents := &fakeIntents{}

	if _, err := newService(store, intents, fakeParser{}).StartCheckout(context.Background(), uuid.New(), store.quote.BookingID); err != nil {
		t.Fatal(err)
	}
	if intents.params[0].ManualCapture {
		t.Fatal("an already approved booking must be charged straight away")
	}
}

func TestCheckoutRefusesABookingWhoseCardIsAlreadyOnHold(t *testing.T) {
	quote := pricedQuote()
	quote.BookingStatus = "requested"
	store := &fakeStore{quote: quote, hasPayment: true, existing: Payment{Status: StatusAuthorized}}
	intents := &fakeIntents{}

	_, err := newService(store, intents, fakeParser{}).StartCheckout(context.Background(), uuid.New(), quote.BookingID)

	if !errors.Is(err, ErrAlreadyPaid) || len(intents.params) != 0 {
		t.Fatalf("error = %v, intents = %d", err, len(intents.params))
	}
}

func TestCaptureOnlyTouchesAnAuthorizedHold(t *testing.T) {
	tests := []struct {
		name    string
		store   *fakeStore
		wantErr bool
	}{
		{"authorized", &fakeStore{hasHold: true, hold: PaymentHold{IntentID: "pi_1", Status: StatusAuthorized}}, false},
		{"still pending", &fakeStore{hasHold: true, hold: PaymentHold{IntentID: "pi_1", Status: StatusPending}}, true},
		{"already charged", &fakeStore{hasHold: true, hold: PaymentHold{IntentID: "pi_1", Status: StatusSucceeded}}, true},
		{"no payment", &fakeStore{}, true},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			controller := &controllerStub{}
			service := newService(test.store, &fakeIntents{}, fakeParser{}).WithController(controller)

			err := service.Capture(context.Background(), uuid.New(), uuid.New())

			if test.wantErr != errors.Is(err, ErrNoAuthorizedPayment) {
				t.Fatalf("error = %v", err)
			}
			if test.wantErr && len(controller.captured) != 0 {
				t.Fatal("nothing may be captured without an authorized hold")
			}
			if !test.wantErr && (len(controller.captured) != 1 || controller.captured[0] != "pi_1") {
				t.Fatalf("captured = %v", controller.captured)
			}
		})
	}
}

func TestReleaseCancelsOnlyLiveHolds(t *testing.T) {
	tests := []struct {
		name       string
		store      *fakeStore
		wantCancel bool
	}{
		{"authorized", &fakeStore{hasHold: true, hold: PaymentHold{IntentID: "pi_1", Status: StatusAuthorized}}, true},
		{"pending", &fakeStore{hasHold: true, hold: PaymentHold{IntentID: "pi_1", Status: StatusPending}}, true},
		{"already charged", &fakeStore{hasHold: true, hold: PaymentHold{IntentID: "pi_1", Status: StatusSucceeded}}, false},
		{"already canceled", &fakeStore{hasHold: true, hold: PaymentHold{IntentID: "pi_1", Status: StatusCanceled}}, false},
		{"no payment", &fakeStore{}, false},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			controller := &controllerStub{}
			service := newService(test.store, &fakeIntents{}, fakeParser{}).WithController(controller)

			if err := service.Release(context.Background(), uuid.New(), uuid.New()); err != nil {
				t.Fatal(err)
			}
			if (len(controller.canceled) == 1) != test.wantCancel {
				t.Fatalf("canceled = %v, want cancel = %v", controller.canceled, test.wantCancel)
			}
		})
	}
}

func TestAuthorizedEventTellsTheHostAboutTheRequest(t *testing.T) {
	hostID, guestID, bookingID := uuid.New(), uuid.New(), uuid.New()
	store := &fakeStore{quote: Quote{HostID: hostID}}
	publisher := &publisherStub{}
	parser := fakeParser{event: Event{Type: EventAuthorized, IntentID: "pi_1", GuestID: guestID, BookingID: bookingID}}
	service := newService(store, &fakeIntents{}, parser).WithPublisher(publisher)

	if err := service.HandleWebhook(context.Background(), "sig", nil); err != nil {
		t.Fatal(err)
	}
	if len(store.applied) != 1 || store.applied[0].status != StatusAuthorized {
		t.Fatalf("applied = %+v", store.applied)
	}
	if len(publisher.events) != 1 || publisher.events[0].userID != hostID || publisher.events[0].kind != "booking" {
		t.Fatalf("events = %+v", publisher.events)
	}
}

func TestSucceededEventTellsGuestAndHostTheBookingChanged(t *testing.T) {
	hostID, guestID, bookingID := uuid.New(), uuid.New(), uuid.New()
	store := &fakeStore{quote: Quote{HostID: hostID, BookingStatus: "confirmed"}}
	publisher := &publisherStub{}
	parser := fakeParser{event: Event{Type: EventSucceeded, IntentID: "pi_1", GuestID: guestID, BookingID: bookingID}}

	if err := newService(store, &fakeIntents{}, parser).WithPublisher(publisher).HandleWebhook(context.Background(), "sig", nil); err != nil {
		t.Fatal(err)
	}
	want := bookingEvent{BookingID: bookingID, Status: "confirmed"}
	if len(publisher.events) != 2 || publisher.events[0].userID != guestID || publisher.events[1].userID != hostID {
		t.Fatalf("events = %+v", publisher.events)
	}
	for _, event := range publisher.events {
		if event.kind != "booking" || event.payload != want {
			t.Fatalf("event = %+v", event)
		}
	}
}

func TestCaptureRecordsTheChargeWithoutWaitingForTheWebhook(t *testing.T) {
	tests := []struct {
		name       string
		state      Status
		captureErr error
		applyErr   error
		wantStored bool
		wantErr    bool
	}{
		{name: "charged", state: StatusSucceeded, wantStored: true},
		{name: "still processing at Stripe", state: StatusPending},
		{name: "capture refused", captureErr: errors.New("declined"), wantErr: true},
		{name: "charged but not saved is left to the webhook", state: StatusSucceeded, applyErr: errors.New("db down"), wantStored: true},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			guest := uuid.New()
			store := &fakeStore{hasHold: true, hold: PaymentHold{GuestID: guest, IntentID: "pi_1", Status: StatusAuthorized}, applyErr: test.applyErr}
			controller := &controllerStub{captureState: test.state, err: test.captureErr}
			service := newService(store, &fakeIntents{}, fakeParser{}).WithController(controller)

			err := service.Capture(context.Background(), uuid.New(), uuid.New())

			if (err != nil) != test.wantErr {
				t.Fatalf("error = %v", err)
			}
			if !test.wantStored {
				if len(store.applied) != 0 {
					t.Fatalf("applied = %+v", store.applied)
				}
				return
			}
			want := appliedOutcome{guest, "pi_1", StatusSucceeded}
			if len(store.applied) != 1 || store.applied[0] != want {
				t.Fatalf("applied = %+v", store.applied)
			}
		})
	}
}
