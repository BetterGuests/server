package hostbilling

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/google/uuid"
	"github.com/stripe/stripe-go/v82"
)

func useFakeStripe(t *testing.T, handler http.HandlerFunc) *StripeGateway {
	t.Helper()
	server := httptest.NewServer(handler)
	original := stripe.GetBackend(stripe.APIBackend)
	stripe.SetBackend(stripe.APIBackend, stripe.GetBackendWithConfig(stripe.APIBackend, &stripe.BackendConfig{
		URL: stripe.String(server.URL), MaxNetworkRetries: stripe.Int64(0), LeveledLogger: &stripe.LeveledLogger{},
	}))
	t.Cleanup(func() {
		stripe.SetBackend(stripe.APIBackend, original)
		server.Close()
	})
	return NewStripeGateway("sk_test_fake")
}

func TestOnlyAClearNoFromStripeCountsAsADecline(t *testing.T) {
	for name, test := range map[string]struct {
		status  int
		kind    string
		unknown bool
	}{
		"declined card":      {http.StatusPaymentRequired, "card_error", false},
		"refused request":    {http.StatusBadRequest, "invalid_request_error", false},
		"same key in use":    {http.StatusConflict, "idempotency_error", true},
		"key reused":         {http.StatusBadRequest, "idempotency_error", true},
		"stripe had a fault": {http.StatusInternalServerError, "api_error", true},
		"connection dropped": {0, "", true},
	} {
		t.Run(name, func(t *testing.T) {
			gateway := useFakeStripe(t, func(w http.ResponseWriter, _ *http.Request) {
				if test.status == 0 {
					panic(http.ErrAbortHandler)
				}
				w.WriteHeader(test.status)
				_, _ = fmt.Fprintf(w, `{"error":{"type":%q,"message":"no"}}`, test.kind)
			})
			_, err := gateway.ChargeFee(context.Background(), Account{StripeCustomerID: "cus_1"}, Charge{AmountCents: 100, Currency: "usd"}, "key")
			if err == nil || errors.Is(err, ErrOutcomeUnknown) != test.unknown {
				t.Fatalf("err = %v, want unknown outcome = %v", err, test.unknown)
			}
		})
	}
}

func TestFindFeeReturnsOnlyThisBookingsPaidFee(t *testing.T) {
	bookingID := uuid.New()
	gateway := useFakeStripe(t, func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/payment_intents" || r.URL.Query().Get("customer") != "cus_1" {
			t.Errorf("asked Stripe for %s", r.URL)
		}
		_, _ = fmt.Fprintf(w, `{"object":"list","has_more":false,"data":[
			{"id":"pi_other","status":"succeeded","metadata":{"booking_id":%q}},
			{"id":"pi_declined","status":"requires_payment_method","metadata":{"booking_id":%q}},
			{"id":"pi_paid","status":"succeeded","metadata":{"booking_id":%q}}]}`, uuid.New(), bookingID, bookingID)
	})
	fee, found, err := gateway.FindFee(context.Background(), Account{StripeCustomerID: "cus_1"}, Charge{BookingID: bookingID})
	if err != nil || !found || fee.PaymentIntentID != "pi_paid" {
		t.Fatalf("fee = %+v, %v, %v", fee, found, err)
	}
}
