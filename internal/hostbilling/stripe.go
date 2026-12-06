package hostbilling

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"os"
	"strings"
	"time"

	"github.com/google/uuid"
	"github.com/stripe/stripe-go/v82"
	"github.com/stripe/stripe-go/v82/customer"
	"github.com/stripe/stripe-go/v82/paymentintent"
	"github.com/stripe/stripe-go/v82/refund"
	"github.com/stripe/stripe-go/v82/setupintent"
)

const (
	metadataHostID    = "host_id"
	metadataBookingID = "booking_id"
	metadataReference = "reference"
	feeDescription    = "Better Guests booking fee"
	clockSlack        = 10 * time.Minute
)

type StripeGateway struct{ secretKey string }

func NewStripeGateway(secretKey string) *StripeGateway { return &StripeGateway{secretKey: secretKey} }

func (gateway *StripeGateway) backend() stripe.Backend { return stripe.GetBackend(stripe.APIBackend) }

func (gateway *StripeGateway) CreateCustomer(ctx context.Context, hostID uuid.UUID) (string, error) {
	params := &stripe.CustomerParams{}
	params.Context = ctx
	params.AddMetadata(metadataHostID, hostID.String())
	params.SetIdempotencyKey("host-customer-" + hostID.String())
	created, err := customer.Client{B: gateway.backend(), Key: gateway.secretKey}.New(params)
	if err != nil {
		return "", fmt.Errorf("stripe create customer: %w", err)
	}
	return created.ID, nil
}

func (gateway *StripeGateway) CreateSetupIntent(ctx context.Context, customerID string) (string, error) {
	params := &stripe.SetupIntentParams{
		Customer:           stripe.String(customerID),
		PaymentMethodTypes: stripe.StringSlice([]string{string(stripe.PaymentMethodTypeCard)}),
		Usage:              stripe.String(string(stripe.SetupIntentUsageOffSession)),
	}
	params.Context = ctx
	created, err := setupintent.Client{B: gateway.backend(), Key: gateway.secretKey}.New(params)
	if err != nil {
		return "", fmt.Errorf("stripe create setup intent: %w", err)
	}
	return created.ClientSecret, nil
}

func (gateway *StripeGateway) CompletedSetup(ctx context.Context, setupIntentID string) (CardSetup, error) {
	params := &stripe.SetupIntentParams{}
	params.Context = ctx
	params.AddExpand("payment_method")
	intent, err := setupintent.Client{B: gateway.backend(), Key: gateway.secretKey}.Get(setupIntentID, params)
	if err != nil {
		return CardSetup{}, fmt.Errorf("stripe get setup intent: %w", err)
	}
	if intent.Status != stripe.SetupIntentStatusSucceeded || intent.PaymentMethod == nil || intent.Customer == nil {
		return CardSetup{}, ErrSetupNotComplete
	}
	setup := CardSetup{CustomerID: intent.Customer.ID, PaymentMethodID: intent.PaymentMethod.ID}
	if card := intent.PaymentMethod.Card; card != nil {
		setup.Card = Card{Brand: string(card.Brand), Last4: card.Last4, ExpMonth: int(card.ExpMonth), ExpYear: int(card.ExpYear)}
	}
	return setup, nil
}

func (gateway *StripeGateway) ChargeFee(ctx context.Context, account Account, charge Charge, idempotencyKey string) (FeeResult, error) {
	params := &stripe.PaymentIntentParams{
		Amount:        stripe.Int64(int64(charge.AmountCents)),
		Currency:      stripe.String(charge.Currency),
		Customer:      stripe.String(account.StripeCustomerID),
		PaymentMethod: stripe.String(account.PaymentMethodID),
		Confirm:       stripe.Bool(true),
		OffSession:    stripe.Bool(true),
		Description:   stripe.String(feeDescription),
	}
	params.Context = ctx
	params.AddMetadata(metadataHostID, charge.HostID.String())
	params.AddMetadata(metadataBookingID, charge.BookingID.String())
	params.SetIdempotencyKey(idempotencyKey)
	intent, err := paymentintent.Client{B: gateway.backend(), Key: gateway.secretKey}.New(params)
	if err != nil {
		return FeeResult{}, chargeError("stripe charge host fee", err)
	}
	if intent.Status != stripe.PaymentIntentStatusSucceeded {
		return FeeResult{}, errors.New("the card needs another step before it can be charged")
	}
	return FeeResult{PaymentIntentID: intent.ID}, nil
}

func (gateway *StripeGateway) ChargeOnce(ctx context.Context, account Account, charge OneOffCharge, idempotencyKey string) (FeeResult, error) {
	params := &stripe.PaymentIntentParams{
		Amount:        stripe.Int64(int64(charge.AmountCents)),
		Currency:      stripe.String(charge.Currency),
		Customer:      stripe.String(account.StripeCustomerID),
		PaymentMethod: stripe.String(account.PaymentMethodID),
		Confirm:       stripe.Bool(true),
		OffSession:    stripe.Bool(true),
		Description:   stripe.String(charge.Description),
	}
	params.Context = ctx
	params.AddMetadata(metadataHostID, charge.HostID.String())
	params.AddMetadata(metadataReference, charge.Reference)
	params.SetIdempotencyKey(idempotencyKey)
	intent, err := paymentintent.Client{B: gateway.backend(), Key: gateway.secretKey}.New(params)
	if err != nil {
		return FeeResult{}, chargeError("stripe charge host", err)
	}
	if intent.Status != stripe.PaymentIntentStatusSucceeded {
		return FeeResult{}, errors.New("the card needs another step before it can be charged")
	}
	return FeeResult{PaymentIntentID: intent.ID}, nil
}

func (gateway *StripeGateway) FindFee(ctx context.Context, account Account, charge Charge) (FeeResult, bool, error) {
	params := &stripe.PaymentIntentListParams{Customer: stripe.String(account.StripeCustomerID)}
	params.Context = ctx
	params.Limit = stripe.Int64(100)
	if !charge.CreatedAt.IsZero() {
		params.CreatedRange = &stripe.RangeQueryParams{GreaterThanOrEqual: charge.CreatedAt.Add(-clockSlack).Unix()}
	}
	intents := paymentintent.Client{B: gateway.backend(), Key: gateway.secretKey}.List(params)
	for intents.Next() {
		intent := intents.PaymentIntent()
		if intent.Metadata[metadataBookingID] == charge.BookingID.String() && intent.Status == stripe.PaymentIntentStatusSucceeded {
			return FeeResult{PaymentIntentID: intent.ID}, true, nil
		}
	}
	if err := intents.Err(); err != nil {
		return FeeResult{}, false, fmt.Errorf("stripe find host fee: %w", err)
	}
	return FeeResult{}, false, nil
}

// chargeError separates a clear no from Stripe (a declined card, a refused
// request) from a reply that leaves the outcome open.
func chargeError(action string, err error) error {
	var stripeErr *stripe.Error
	if errors.As(err, &stripeErr) &&
		stripeErr.Type != stripe.ErrorTypeIdempotency &&
		stripeErr.HTTPStatusCode >= http.StatusBadRequest &&
		stripeErr.HTTPStatusCode < http.StatusInternalServerError &&
		stripeErr.HTTPStatusCode != http.StatusConflict {
		return fmt.Errorf("%s: %w", action, err)
	}
	return fmt.Errorf("%s: %w: %w", action, ErrOutcomeUnknown, err)
}

func (gateway *StripeGateway) Refund(ctx context.Context, paymentIntentID, idempotencyKey string) error {
	params := &stripe.RefundParams{PaymentIntent: stripe.String(paymentIntentID)}
	params.Context = ctx
	params.SetIdempotencyKey(idempotencyKey)
	_, err := refund.Client{B: gateway.backend(), Key: gateway.secretKey}.New(params)
	var stripeErr *stripe.Error
	if errors.As(err, &stripeErr) && stripeErr.Code == stripe.ErrorCodeChargeAlreadyRefunded {
		return nil
	}
	if err != nil {
		return fmt.Errorf("stripe refund host fee: %w", err)
	}
	return nil
}

func SecretKeyFromEnv() string { return strings.TrimSpace(os.Getenv("STRIPE_SECRET_KEY")) }
