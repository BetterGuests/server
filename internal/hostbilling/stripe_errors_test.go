package hostbilling

import (
	"errors"
	"fmt"
	"strings"
	"testing"

	"github.com/stripe/stripe-go/v82"
)

func TestStripeErrorsNeverPrintThePaymentSecret(t *testing.T) {
	declined := &stripe.Error{
		Msg:           "Your card was declined.",
		Code:          stripe.ErrorCodeCardDeclined,
		PaymentIntent: &stripe.PaymentIntent{ID: "pi_1", ClientSecret: "pi_1_secret_abc"},
	}
	wrapped := fmt.Errorf("stripe charge host fee: %w", withoutSecrets(declined))

	if strings.Contains(wrapped.Error(), "secret") {
		t.Fatalf("error text leaks the secret: %s", wrapped)
	}
	if !strings.Contains(wrapped.Error(), "Your card was declined.") {
		t.Fatalf("error text lost the reason: %s", wrapped)
	}
	var original *stripe.Error
	if !errors.As(wrapped, &original) || original != declined {
		t.Fatal("callers can no longer inspect the Stripe error")
	}
}
