package cancellations

import (
	"fmt"
	"testing"

	"github.com/google/uuid"
	"github.com/stripe/stripe-go/v82"
)

func TestCancellationRefundsAreNotMistakenForSettlementRefunds(t *testing.T) {
	booking := uuid.New()
	params := refundParams(PendingRefund{BookingID: booking, Source: SourceCancellation, PaymentIntentID: "pi_1", AmountCents: 500})
	if _, settlement := params.Metadata["settlement_booking_id"]; settlement {
		t.Fatal("uses the settlement metadata key")
	}
	if params.Metadata["cancellation_booking_id"] != booking.String() || *params.Amount != 500 {
		t.Fatalf("params = %+v", params.Metadata)
	}
}

func TestAnEarlierRefundStandsUnlessEveryAttemptDied(t *testing.T) {
	dead := &stripe.Refund{ID: "re_dead", Status: stripe.RefundStatusFailed}
	waiting := &stripe.Refund{ID: "re_waiting", Status: stripe.RefundStatusPending}
	cases := map[string]struct {
		refunds []*stripe.Refund
		want    RefundResult
		exists  bool
	}{
		"none yet":              {},
		"only a failed one":     {[]*stripe.Refund{dead}, RefundResult{ID: "re_dead", Status: RefundFailed}, true},
		"a newer one waiting":   {[]*stripe.Refund{dead, waiting}, RefundResult{ID: "re_waiting", Status: RefundPending}, true},
		"cancelled counts dead": {[]*stripe.Refund{{ID: "re_x", Status: stripe.RefundStatusCanceled}}, RefundResult{ID: "re_x", Status: RefundFailed}, true},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			got, exists := standingRefund(test.refunds)
			if got != test.want || exists != test.exists {
				t.Fatalf("got %+v exists %v", got, exists)
			}
		})
	}
}

func TestARefundAlreadyBeingSentIsNotAFailure(t *testing.T) {
	cases := map[string]struct {
		err  error
		busy bool
	}{
		"the other attempt holds the key": {fmt.Errorf("stripe: %w", &stripe.Error{Code: stripe.ErrorCodeIdempotencyKeyInUse}), true},
		"a real refusal":                  {&stripe.Error{Code: stripe.ErrorCodeBalanceInsufficient}, false},
		"no error":                        {nil, false},
	}
	for name, test := range cases {
		if anotherAttemptInFlight(test.err) != test.busy {
			t.Fatalf("%s: busy = %v", name, !test.busy)
		}
	}
}
