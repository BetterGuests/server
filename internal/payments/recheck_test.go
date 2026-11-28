package payments

import (
	"context"
	"errors"
	"testing"

	"github.com/google/uuid"
	"github.com/stripe/stripe-go/v82"
)

func TestAPaymentStripeAlreadyDecidedIsCorrected(t *testing.T) {
	cases := map[string]struct {
		stored, atStripe Status
		corrected        int
	}{
		"a card hold whose event never came": {StatusPending, StatusAuthorized, 1},
		"a charge whose event never came":    {StatusPending, StatusSucceeded, 1},
		"a hold Stripe already released":     {StatusAuthorized, StatusCanceled, 1},
		"a hold that is still correct":       {StatusAuthorized, StatusAuthorized, 0},
		"a checkout nobody finished":         {StatusPending, StatusPending, 0},
		"a failed card left for another try": {StatusFailed, StatusPending, 0},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			store := &fakeStore{quote: pricedQuote(), unconfirmed: []UnconfirmedPayment{{BookingID: uuid.New(), GuestID: uuid.New(), IntentID: "pi_1", Status: test.stored}}}
			service := newService(store, &fakeIntents{}, fakeParser{}).WithController(&controllerStub{earlier: IntentState{Status: test.atStripe}})

			corrected, err := service.RecheckUnconfirmed(context.Background())

			if err != nil || corrected != test.corrected || len(store.rechecked) != 1 {
				t.Fatalf("corrected = %d, rechecked = %v, error = %v", corrected, store.rechecked, err)
			}
		})
	}
}

func TestEveryRefundEventIsRecorded(t *testing.T) {
	for _, eventType := range []string{EventRefundCreated, EventRefundUpdated, EventRefundFailed} {
		store := &fakeStore{}
		event := Event{Type: eventType, Refund: &RefundNotice{ID: "re_1", IntentID: "pi_1", Status: "failed"}}

		err := newService(store, &fakeIntents{}, fakeParser{event: event}).HandleWebhook(context.Background(), "sig", nil)

		if err != nil || len(store.refunds) != 1 {
			t.Fatalf("%s: refunds = %+v, error = %v", eventType, store.refunds, err)
		}
	}
}

func TestARefundIsTracedToTheFlowThatMadeIt(t *testing.T) {
	cases := map[string]map[string]string{
		RefundSourceCancellation: {"cancellation_booking_id": "b"},
		RefundSourceReport:       {"report_booking_id": "b"},
		RefundSourceSettlement:   {"settlement_booking_id": "b"},
		"":                       {"note": "sent from the Dashboard"},
	}
	for want, metadata := range cases {
		if got := refundNotice(stripe.Refund{Metadata: metadata}).Source; got != want {
			t.Fatalf("source = %q, want %q", got, want)
		}
	}
}

type refundReader struct {
	notice RefundNotice
	err    error
}

func (reader refundReader) LookupRefund(context.Context, string) (RefundNotice, bool, error) {
	return reader.notice, reader.err == nil, reader.err
}

func TestASentRefundIsCheckedAgainstStripeAndKeepsItsOwnSource(t *testing.T) {
	store := &fakeStore{sent: []SentRefund{{ID: "re_1", IntentID: "pi_1", Source: RefundSourceReport}}}
	reader := refundReader{notice: RefundNotice{ID: "re_1", Status: "failed", AmountCents: 500}}

	checked, err := newService(store, &fakeIntents{}, fakeParser{}).WithRefundReader(reader).RecheckRefunds(context.Background())

	want := RefundNotice{ID: "re_1", IntentID: "pi_1", Status: "failed", Source: RefundSourceReport, AmountCents: 500}
	if err != nil || checked != 1 || len(store.refunds) != 1 || store.refunds[0] != want {
		t.Fatalf("checked = %d, refunds = %+v, error = %v", checked, store.refunds, err)
	}
}

func TestARefundStripeCannotAnswerForIsLeftAloneAndTriedLater(t *testing.T) {
	store := &fakeStore{sent: []SentRefund{{ID: "re_1"}}}

	checked, err := newService(store, &fakeIntents{}, fakeParser{}).
		WithRefundReader(refundReader{err: errors.New("stripe down")}).RecheckRefunds(context.Background())

	if err == nil || checked != 0 || len(store.refunds) != 0 || len(store.checked) != 1 {
		t.Fatalf("checked = %d, refunds = %+v, marked = %v, error = %v", checked, store.refunds, store.checked, err)
	}
}
