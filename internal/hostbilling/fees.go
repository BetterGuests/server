package hostbilling

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"strconv"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/fees"
	"github.com/google/uuid"
)

// The booking fee moves through these steps:
//
//	claim   -> one worker records the attempt before any money moves
//	settle  -> it stores charged or failed
//	reverse -> a cancelled stay owes the money back until the refund is done
//
// When Stripe does not answer, the claim stays and the next retry asks Stripe
// what happened before it charges again.

const (
	retryEvery     = 15 * time.Minute
	retryAfter     = time.Hour
	retryBatchSize = 50
	reverseTries   = 3
)

func (service *Service) Charge(ctx context.Context, hostID, bookingID uuid.UUID, baseCents int, currency string) error {
	ctx, cancel := finishEvenIfCallerLeaves(ctx)
	defer cancel()
	existing, found, err := service.store.Charge(ctx, hostID, bookingID)
	if err != nil {
		return err
	}
	if found && existing.Status != StatusFailed {
		return nil
	}
	charge := Charge{
		BookingID:   bookingID,
		HostID:      hostID,
		BaseCents:   baseCents,
		AmountCents: fees.HostBookingFee(baseCents),
		Currency:    currency,
		Attempts:    1,
	}
	if found {
		charge.Attempts = existing.Attempts + 1
		charge.CreatedAt = existing.CreatedAt
	}
	return service.attempt(ctx, charge)
}

func (service *Service) attempt(ctx context.Context, charge Charge) error {
	claimed, err := service.store.ClaimCharge(ctx, charge)
	if err != nil || !claimed {
		return err
	}
	account, found, err := service.store.Account(ctx, charge.HostID)
	if err != nil {
		return err
	}
	if !found || account.PaymentMethodID == "" {
		return service.fail(ctx, charge, ErrNoCard)
	}
	if charge.AmountCents == 0 {
		return service.succeed(ctx, charge, "")
	}
	if charge.Attempts > 1 {
		taken, found, err := service.findFee(ctx, account, charge)
		if err != nil {
			return service.fail(ctx, charge, fmt.Errorf("check the earlier attempt: %w", err))
		}
		if found {
			return service.succeed(ctx, charge, taken.PaymentIntentID)
		}
	}
	result, err := service.chargeFee(ctx, account, charge)
	if errors.Is(err, ErrOutcomeUnknown) {
		// The claim stays in place, so nothing retries until it expires.
		slog.Error("Host fee outcome unknown, checking with Stripe on the next retry",
			"booking_id", charge.BookingID, "host_id", charge.HostID, "error", err)
		return nil
	}
	if err != nil {
		return service.fail(ctx, charge, err)
	}
	return service.succeed(ctx, charge, result.PaymentIntentID)
}

func (service *Service) findFee(ctx context.Context, account Account, charge Charge) (FeeResult, bool, error) {
	ctx, cancel := context.WithTimeout(ctx, stripeTimeout)
	defer cancel()
	return service.gateway.FindFee(ctx, account, charge)
}

func (service *Service) chargeFee(ctx context.Context, account Account, charge Charge) (FeeResult, error) {
	ctx, cancel := context.WithTimeout(ctx, stripeTimeout)
	defer cancel()
	key := "host-fee-" + charge.BookingID.String() + "-" + strconv.Itoa(charge.Attempts)
	return service.gateway.ChargeFee(ctx, account, charge, key)
}

func (service *Service) succeed(ctx context.Context, charge Charge, paymentIntentID string) error {
	charge.Status = StatusCharged
	charge.PaymentIntentID = paymentIntentID
	charge.FailureReason = ""
	settled, err := service.store.SettleCharge(ctx, charge)
	if err != nil || settled {
		return err
	}
	stored, found, err := service.store.Charge(ctx, charge.HostID, charge.BookingID)
	if err != nil || !found || stored.Status != StatusReversed {
		return err
	}
	// The stay was cancelled while the card was being charged.
	stored.PaymentIntentID = paymentIntentID
	return service.refund(ctx, stored)
}

func (service *Service) fail(ctx context.Context, charge Charge, cause error) error {
	slog.Warn("Host fee charge failed", "booking_id", charge.BookingID, "host_id", charge.HostID, "error", cause)
	charge.Status = StatusFailed
	charge.FailureReason = cause.Error()
	_, err := service.store.SettleCharge(ctx, charge)
	return err
}

func (service *Service) Reverse(ctx context.Context, hostID, bookingID uuid.UUID) error {
	ctx, cancel := finishEvenIfCallerLeaves(ctx)
	defer cancel()
	for range reverseTries {
		charge, found, err := service.store.Charge(ctx, hostID, bookingID)
		if err != nil {
			return err
		}
		if !found || charge.Status == StatusReversed {
			return nil
		}
		reversed, err := service.store.MarkReversed(ctx, charge)
		if err != nil {
			return err
		}
		if reversed {
			return service.refund(ctx, charge)
		}
	}
	return fmt.Errorf("host fee for booking %s kept changing while it was being reversed", bookingID)
}

// refund gives back whatever Stripe took for a reversed fee. The refund stays
// due until this succeeds, and RetryRefunds keeps trying.
func (service *Service) refund(ctx context.Context, charge Charge) error {
	intentID, err := service.takenFee(ctx, charge)
	if err != nil {
		return err
	}
	if intentID != "" {
		if err := service.gateway.Refund(ctx, intentID, "host-fee-refund-"+charge.BookingID.String()); err != nil {
			return fmt.Errorf("refund host fee: %w", err)
		}
	} else if charge.Claimed {
		// A charge may still be on its way to Stripe, so look again later.
		return nil
	}
	return service.store.FinishRefund(ctx, charge)
}

func (service *Service) takenFee(ctx context.Context, charge Charge) (string, error) {
	if charge.PaymentIntentID != "" {
		return charge.PaymentIntentID, nil
	}
	account, found, err := service.store.Account(ctx, charge.HostID)
	if err != nil || !found {
		return "", err
	}
	taken, _, err := service.findFee(ctx, account, charge)
	return taken.PaymentIntentID, err
}

func (service *Service) retryHost(ctx context.Context, hostID uuid.UUID) {
	failed, err := service.store.FailedCharges(ctx, retryBatchSize, 0, hostID)
	if err != nil {
		slog.Error("List failed host fees", "error", err)
		return
	}
	for _, item := range failed {
		service.retry(ctx, item)
	}
}

func (service *Service) RetryFailed(ctx context.Context) (int, error) {
	failed, err := service.store.FailedCharges(ctx, retryBatchSize, retryAfter, uuid.Nil)
	if err != nil {
		return 0, err
	}
	for _, item := range failed {
		service.retry(ctx, item)
	}
	return len(failed), nil
}

func (service *Service) retry(ctx context.Context, item FailedCharge) {
	ctx, cancel := finishEvenIfCallerLeaves(ctx)
	defer cancel()
	existing, found, err := service.store.Charge(ctx, item.HostID, item.BookingID)
	if err != nil || !found || existing.Status != StatusFailed {
		return
	}
	existing.Attempts++
	if err := service.attempt(ctx, existing); err != nil {
		slog.Error("Retry host fee", "booking_id", item.BookingID, "error", err)
	}
}

func (service *Service) RetryRefunds(ctx context.Context) (int, error) {
	due, err := service.store.DueRefunds(ctx, retryBatchSize, retryAfter)
	if err != nil {
		return 0, err
	}
	for _, item := range due {
		if err := service.retryRefund(ctx, item); err != nil {
			slog.Error("Retry host fee refund", "booking_id", item.BookingID, "host_id", item.HostID, "error", err)
		}
	}
	return len(due), nil
}

func (service *Service) retryRefund(ctx context.Context, item FailedCharge) error {
	ctx, cancel := finishEvenIfCallerLeaves(ctx)
	defer cancel()
	charge, found, err := service.store.Charge(ctx, item.HostID, item.BookingID)
	if err != nil || !found || charge.Status != StatusReversed {
		return err
	}
	return service.refund(ctx, charge)
}

func (service *Service) Run(ctx context.Context) {
	ticker := time.NewTicker(retryEvery)
	defer ticker.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
			if _, err := service.RetryFailed(ctx); err != nil {
				slog.Error("Retry failed host fees", "error", err)
			}
			if _, err := service.RetryRefunds(ctx); err != nil {
				slog.Error("Retry host fee refunds", "error", err)
			}
		}
	}
}
