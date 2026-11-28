package cancellations

import (
	"context"
	"errors"
	"fmt"

	"github.com/stripe/stripe-go/v82"
	"github.com/stripe/stripe-go/v82/refund"
)

type StripeGateway struct{ secretKey string }

func NewStripeGateway(secretKey string) *StripeGateway {
	return &StripeGateway{secretKey: secretKey}
}

func refundParams(pending PendingRefund) *stripe.RefundParams {
	params := &stripe.RefundParams{
		PaymentIntent: stripe.String(pending.PaymentIntentID),
		Amount:        stripe.Int64(int64(pending.AmountCents)),
		Reason:        stripe.String(string(stripe.RefundReasonRequestedByCustomer)),
	}
	params.AddMetadata(metadataKey(pending.Source), pending.BookingID.String())
	params.SetIdempotencyKey(refundIdempotencyPrefix + string(pending.Source) + "-" + pending.BookingID.String())
	return params
}

func metadataKey(source RefundSource) string {
	return string(source) + refundMetadataSuffix
}

func (gateway *StripeGateway) Refund(ctx context.Context, pending PendingRefund) (RefundResult, error) {
	client := refund.Client{B: stripe.GetBackend(stripe.APIBackend), Key: gateway.secretKey}
	list := &stripe.RefundListParams{PaymentIntent: stripe.String(pending.PaymentIntentID)}
	list.Context = ctx
	found := client.List(list)
	var earlier []*stripe.Refund
	for found.Next() {
		if item := found.Refund(); item.Metadata[metadataKey(pending.Source)] == pending.BookingID.String() {
			earlier = append(earlier, item)
		}
	}
	if err := found.Err(); err != nil {
		return RefundResult{}, fmt.Errorf("stripe list refunds: %w", err)
	}
	if result, exists := standingRefund(earlier); exists {
		return result, nil
	}
	params := refundParams(pending)
	params.Context = ctx
	created, err := client.New(params)
	if anotherAttemptInFlight(err) {
		return RefundResult{Status: RefundPending}, nil
	}
	if err != nil {
		return RefundResult{}, fmt.Errorf("stripe refund: %w", err)
	}
	return refundResult(created), nil
}

func anotherAttemptInFlight(err error) bool {
	var failure *stripe.Error
	return errors.As(err, &failure) && failure.Code == stripe.ErrorCodeIdempotencyKeyInUse
}

func standingRefund(refunds []*stripe.Refund) (RefundResult, bool) {
	var dead RefundResult
	for _, item := range refunds {
		result := refundResult(item)
		if result.Status != RefundFailed {
			return result, true
		}
		dead = result
	}
	return dead, dead.ID != ""
}

func refundResult(item *stripe.Refund) RefundResult {
	result := RefundResult{ID: item.ID, Status: RefundPending}
	switch item.Status {
	case stripe.RefundStatusSucceeded:
		result.Status = RefundSucceeded
	case stripe.RefundStatusFailed, stripe.RefundStatusCanceled:
		result.Status = RefundFailed
	}
	return result
}
