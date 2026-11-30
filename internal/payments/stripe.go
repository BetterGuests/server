package payments

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"strings"
	"time"

	"github.com/google/uuid"
	"github.com/stripe/stripe-go/v82"
	"github.com/stripe/stripe-go/v82/paymentintent"
	"github.com/stripe/stripe-go/v82/refund"
	"github.com/stripe/stripe-go/v82/webhook"
)

type StripeGateway struct {
	secretKey     string
	webhookSecret string
}

func NewStripeGateway(config Config) *StripeGateway {
	return &StripeGateway{secretKey: config.SecretKey, webhookSecret: config.WebhookSecret}
}

func (gateway *StripeGateway) CreateIntent(ctx context.Context, params IntentParams) (Intent, error) {
	types := paymentMethodTypes(params.AmountCents, params.Currency)
	intent, err := gateway.newIntent(ctx, params, types)
	if payLaterWasRefused(err, types) {
		slog.Warn("Pay later was refused, offering cards alone", "error", err)
		intent, err = gateway.newIntent(ctx, params, []string{string(stripe.PaymentMethodTypeCard)})
	}
	if err != nil {
		return Intent{}, fmt.Errorf("stripe create payment intent: %w", err)
	}
	return Intent{ID: intent.ID, ClientSecret: intent.ClientSecret}, nil
}

func (gateway *StripeGateway) newIntent(ctx context.Context, params IntentParams, types []string) (*stripe.PaymentIntent, error) {
	request := &stripe.PaymentIntentParams{
		Amount:             stripe.Int64(int64(params.AmountCents)),
		Currency:           stripe.String(params.Currency),
		PaymentMethodTypes: stripe.StringSlice(types),
	}
	if params.ManualCapture {
		request.CaptureMethod = stripe.String(string(stripe.PaymentIntentCaptureMethodManual))
	}
	if params.ChallengeCard {
		// Ask the bank to challenge the cardholder. The bank decides; Stripe
		// reports the outcome on the charge (three_d_secure.result).
		request.PaymentMethodOptions = &stripe.PaymentIntentPaymentMethodOptionsParams{
			Card: &stripe.PaymentIntentPaymentMethodOptionsCardParams{
				RequestThreeDSecure: stripe.String(string(stripe.PaymentIntentPaymentMethodOptionsCardRequestThreeDSecureChallenge)),
			},
		}
	}
	request.Context = ctx
	request.AddMetadata(MetadataBookingID, params.BookingID.String())
	request.AddMetadata(MetadataGuestID, params.GuestID.String())
	request.SetIdempotencyKey(params.IdempotencyKey + "-" + strings.Join(types, "+"))
	return gateway.client().New(request)
}

func (gateway *StripeGateway) client() paymentintent.Client {
	return paymentintent.Client{B: stripe.GetBackend(stripe.APIBackend), Key: gateway.secretKey}
}

func (gateway *StripeGateway) Lookup(ctx context.Context, intentID string) (IntentState, bool, error) {
	params := &stripe.PaymentIntentParams{}
	params.Context = ctx
	intent, err := gateway.client().Get(intentID, params)
	if missingIntent(err) {
		return IntentState{}, false, nil
	}
	if err != nil {
		return IntentState{}, false, fmt.Errorf("stripe get payment intent: %w", err)
	}
	return intentState(intent), true, nil
}

func intentState(intent *stripe.PaymentIntent) IntentState {
	return IntentState{
		Intent:        Intent{ID: intent.ID, ClientSecret: intent.ClientSecret},
		Status:        lookedUpStatus(intent.Status),
		AmountCents:   int(intent.Amount),
		ManualCapture: intent.CaptureMethod == stripe.PaymentIntentCaptureMethodManual,
	}
}

func lookedUpStatus(status stripe.PaymentIntentStatus) Status {
	switch status {
	case stripe.PaymentIntentStatusRequiresCapture:
		return StatusAuthorized
	case stripe.PaymentIntentStatusSucceeded:
		return StatusSucceeded
	case stripe.PaymentIntentStatusProcessing:
		return StatusProcessing
	case stripe.PaymentIntentStatusCanceled:
		return StatusCanceled
	}
	return StatusPending
}

func missingIntent(err error) bool {
	var failure *stripe.Error
	return errors.As(err, &failure) && failure.Code == stripe.ErrorCodeResourceMissing
}

func (gateway *StripeGateway) Capture(ctx context.Context, intentID string) (Status, error) {
	params := &stripe.PaymentIntentCaptureParams{}
	params.Context = ctx
	params.SetIdempotencyKey("capture-" + intentID)
	intent, err := gateway.client().Capture(intentID, params)
	if err != nil {
		return "", fmt.Errorf("stripe capture payment intent: %w", err)
	}
	if intent.Status != stripe.PaymentIntentStatusSucceeded {
		return StatusPending, nil
	}
	return StatusSucceeded, nil
}

func (gateway *StripeGateway) Cancel(ctx context.Context, intentID string) error {
	params := &stripe.PaymentIntentCancelParams{}
	params.Context = ctx
	_, err := gateway.client().Cancel(intentID, params)
	if err != nil && !alreadyCanceled(err) {
		return fmt.Errorf("stripe cancel payment intent: %w", err)
	}
	return nil
}

func alreadyCanceled(err error) bool {
	var failure *stripe.Error
	return errors.As(err, &failure) &&
		failure.Code == stripe.ErrorCodePaymentIntentUnexpectedState &&
		failure.PaymentIntent != nil &&
		failure.PaymentIntent.Status == stripe.PaymentIntentStatusCanceled
}

func (gateway *StripeGateway) ReturnCharge(ctx context.Context, intentID string, bookingID uuid.UUID) error {
	params := &stripe.RefundParams{PaymentIntent: stripe.String(intentID)}
	params.Context = ctx
	params.AddMetadata(RefundSourceCancellation+refundMetadataSuffix, bookingID.String())
	params.SetIdempotencyKey(returnedChargePrefix + intentID)
	client := refund.Client{B: stripe.GetBackend(stripe.APIBackend), Key: gateway.secretKey}
	if _, err := client.New(params); err != nil && !alreadyReturned(err) {
		return fmt.Errorf("stripe refund payment intent: %w", err)
	}
	return nil
}

func alreadyReturned(err error) bool {
	var failure *stripe.Error
	return errors.As(err, &failure) && failure.Code == stripe.ErrorCodeChargeAlreadyRefunded
}

func (gateway *StripeGateway) ParseEvent(body []byte, signature string) (Event, error) {
	event, err := webhook.ConstructEventWithOptions(body, signature, gateway.webhookSecret, webhook.ConstructEventOptions{
		IgnoreAPIVersionMismatch: true,
	})
	if err != nil {
		return Event{}, fmt.Errorf("%w: %v", ErrInvalidSignature, err)
	}

	parsed := Event{ID: event.ID, Type: string(event.Type), OccurredAt: time.Unix(event.Created, 0).UTC(), TestMode: !event.Livemode}
	if isDisputeEvent(parsed.Type) {
		var dispute stripe.Dispute
		if err := json.Unmarshal(event.Data.Raw, &dispute); err != nil {
			return Event{}, errors.Join(ErrInvalidPayload, err)
		}
		parsed.Dispute = &Dispute{ID: dispute.ID, Status: string(dispute.Status), Reason: string(dispute.Reason), AmountCents: int(dispute.Amount)}
		if dispute.PaymentIntent != nil {
			parsed.Dispute.IntentID = dispute.PaymentIntent.ID
		}
		return parsed, nil
	}
	if isRefundEvent(parsed.Type) {
		var changed stripe.Refund
		if err := json.Unmarshal(event.Data.Raw, &changed); err != nil {
			return Event{}, errors.Join(ErrInvalidPayload, err)
		}
		parsed.Refund = refundNotice(changed)
		return parsed, nil
	}
	if _, relevant := statusForEvent(parsed.Type); !relevant {
		return parsed, nil
	}

	var intent stripe.PaymentIntent
	if err := json.Unmarshal(event.Data.Raw, &intent); err != nil {
		return Event{}, errors.Join(ErrInvalidPayload, err)
	}
	parsed.IntentID = intent.ID
	if guestID, err := uuid.Parse(intent.Metadata[MetadataGuestID]); err == nil {
		parsed.GuestID = guestID
	}
	if bookingID, err := uuid.Parse(intent.Metadata[MetadataBookingID]); err == nil {
		parsed.BookingID = bookingID
	}
	return parsed, nil
}

func (gateway *StripeGateway) LookupRefund(ctx context.Context, refundID string) (RefundNotice, bool, error) {
	params := &stripe.RefundParams{}
	params.Context = ctx
	client := refund.Client{B: stripe.GetBackend(stripe.APIBackend), Key: gateway.secretKey}
	found, err := client.Get(refundID, params)
	if missingIntent(err) {
		return RefundNotice{}, false, nil
	}
	if err != nil {
		return RefundNotice{}, false, fmt.Errorf("stripe get refund: %w", err)
	}
	return *refundNotice(*found), true, nil
}

func refundNotice(item stripe.Refund) *RefundNotice {
	notice := &RefundNotice{ID: item.ID, Status: string(item.Status), Source: refundSource(item.Metadata), AmountCents: int(item.Amount)}
	if item.PaymentIntent != nil {
		notice.IntentID = item.PaymentIntent.ID
	}
	return notice
}

func refundSource(metadata map[string]string) string {
	for _, source := range []string{RefundSourceCancellation, RefundSourceReport, RefundSourceSettlement} {
		if metadata[source+refundMetadataSuffix] != "" {
			return source
		}
	}
	return ""
}

// CardFingerprint reads the fingerprint of the card behind a payment. Stripe
// gives the same fingerprint for the same card number within one account.
// Only a keyed hash of it is stored (internal/trust).
func (gateway *StripeGateway) CardFingerprint(ctx context.Context, intentID string) (string, error) {
	params := &stripe.PaymentIntentParams{}
	params.Context = ctx
	params.AddExpand("payment_method")
	intent, err := gateway.client().Get(intentID, params)
	if err != nil {
		return "", fmt.Errorf("stripe get payment intent: %w", err)
	}
	if intent.PaymentMethod == nil || intent.PaymentMethod.Card == nil {
		return "", nil
	}
	return intent.PaymentMethod.Card.Fingerprint, nil
}
