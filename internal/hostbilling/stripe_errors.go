package hostbilling

import (
	"errors"
	"fmt"

	"github.com/stripe/stripe-go/v82"
)

type redactedStripeError struct{ cause *stripe.Error }

func (redacted redactedStripeError) Error() string {
	return fmt.Sprintf("%s (type=%s code=%s decline_code=%s request_id=%s)",
		redacted.cause.Msg, redacted.cause.Type, redacted.cause.Code, redacted.cause.DeclineCode, redacted.cause.RequestID)
}

func (redacted redactedStripeError) Unwrap() error { return redacted.cause }

func withoutSecrets(err error) error {
	var stripeError *stripe.Error
	if errors.As(err, &stripeError) {
		return redactedStripeError{cause: stripeError}
	}
	return err
}
