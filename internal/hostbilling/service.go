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

const (
	retryEvery     = 15 * time.Minute
	retryAfter     = time.Hour
	retryBatchSize = 50
)

type Service struct {
	store   Store
	gateway Gateway
}

func NewService(store Store, gateway Gateway) *Service {
	return &Service{store: store, gateway: gateway}
}

func (service *Service) Summary(ctx context.Context, hostID uuid.UUID) (Summary, error) {
	account, found, err := service.store.Account(ctx, hostID)
	if err != nil {
		return Summary{}, err
	}
	held, err := service.store.OnHold(ctx, hostID)
	if err != nil {
		return Summary{}, err
	}
	summary := Summary{OnHold: held}
	if found && account.PaymentMethodID != "" {
		summary.HasCard = true
		card := account.Card
		summary.Card = &card
	}
	return summary, nil
}

func (service *Service) HasCard(ctx context.Context, hostID uuid.UUID) (bool, error) {
	summary, err := service.Summary(ctx, hostID)
	return summary.HasCard, err
}

func (service *Service) OnHold(ctx context.Context, hostID uuid.UUID) (bool, error) {
	return service.store.OnHold(ctx, hostID)
}

func (service *Service) StartCardSetup(ctx context.Context, hostID uuid.UUID) (SetupSession, error) {
	account, found, err := service.store.Account(ctx, hostID)
	if err != nil {
		return SetupSession{}, err
	}
	if !found {
		customerID, err := service.gateway.CreateCustomer(ctx, hostID)
		if err != nil {
			return SetupSession{}, err
		}
		account, err = service.store.SaveCustomer(ctx, hostID, customerID)
		if err != nil {
			return SetupSession{}, err
		}
	}
	secret, err := service.gateway.CreateSetupIntent(ctx, account.StripeCustomerID)
	if err != nil {
		return SetupSession{}, err
	}
	return SetupSession{ClientSecret: secret}, nil
}

func (service *Service) FinishCardSetup(ctx context.Context, hostID uuid.UUID, setupIntentID string) (Summary, error) {
	account, found, err := service.store.Account(ctx, hostID)
	if err != nil {
		return Summary{}, err
	}
	if !found {
		return Summary{}, ErrSetupMismatch
	}
	setup, err := service.gateway.CompletedSetup(ctx, setupIntentID)
	if err != nil {
		return Summary{}, err
	}
	if setup.CustomerID != account.StripeCustomerID {
		return Summary{}, ErrSetupMismatch
	}
	if err := service.store.SaveCard(ctx, hostID, setup); err != nil {
		return Summary{}, err
	}
	service.retryHost(ctx, hostID)
	return service.Summary(ctx, hostID)
}

func (service *Service) Charge(ctx context.Context, hostID, bookingID uuid.UUID, baseCents int, currency string) error {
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
	}
	return service.attempt(ctx, charge)
}

func (service *Service) ChargeOnce(ctx context.Context, charge OneOffCharge) (string, error) {
	account, found, err := service.store.Account(ctx, charge.HostID)
	if err != nil {
		return "", err
	}
	if !found || account.PaymentMethodID == "" {
		return "", ErrNoCard
	}
	result, err := service.gateway.ChargeOnce(ctx, account, charge, "one-off-"+charge.Reference)
	if err != nil {
		return "", err
	}
	return result.PaymentIntentID, nil
}

func (service *Service) RefundOnce(ctx context.Context, paymentIntentID, reference string) error {
	return service.gateway.Refund(ctx, paymentIntentID, "one-off-refund-"+reference)
}

func (service *Service) attempt(ctx context.Context, charge Charge) error {
	account, found, err := service.store.Account(ctx, charge.HostID)
	if err != nil {
		return err
	}
	if !found || account.PaymentMethodID == "" {
		return service.fail(ctx, charge, ErrNoCard)
	}
	if charge.AmountCents == 0 {
		charge.Status = StatusCharged
		return service.store.SaveCharge(ctx, charge)
	}
	key := "host-fee-" + charge.BookingID.String() + "-" + strconv.Itoa(charge.Attempts)
	result, err := service.gateway.ChargeFee(ctx, account, charge, key)
	if err != nil {
		return service.fail(ctx, charge, err)
	}
	charge.Status = StatusCharged
	charge.PaymentIntentID = result.PaymentIntentID
	charge.FailureReason = ""
	return service.store.SaveCharge(ctx, charge)
}

func (service *Service) fail(ctx context.Context, charge Charge, cause error) error {
	slog.Warn("Host fee charge failed", "booking_id", charge.BookingID, "host_id", charge.HostID, "error", cause)
	charge.Status = StatusFailed
	charge.FailureReason = cause.Error()
	return service.store.SaveCharge(ctx, charge)
}

func (service *Service) Reverse(ctx context.Context, hostID, bookingID uuid.UUID) error {
	charge, found, err := service.store.Charge(ctx, hostID, bookingID)
	if err != nil {
		return err
	}
	if !found || charge.Status == StatusReversed {
		return nil
	}
	if charge.Status == StatusCharged && charge.PaymentIntentID != "" {
		if err := service.gateway.Refund(ctx, charge.PaymentIntentID, "host-fee-refund-"+bookingID.String()); err != nil {
			return fmt.Errorf("refund host fee: %w", err)
		}
	}
	charge.Status = StatusReversed
	return service.store.SaveCharge(ctx, charge)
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
	existing, found, err := service.store.Charge(ctx, item.HostID, item.BookingID)
	if err != nil || !found || existing.Status != StatusFailed {
		return
	}
	existing.Attempts++
	if err := service.attempt(ctx, existing); err != nil && !errors.Is(err, ErrNoCard) {
		slog.Error("Retry host fee", "booking_id", item.BookingID, "error", err)
	}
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
		}
	}
}
