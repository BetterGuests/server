package hostbilling

import (
	"context"
	"time"

	"github.com/google/uuid"
)

const (
	stripeTimeout = 20 * time.Second
	moneyTimeout  = 50 * time.Second
)

// finishEvenIfCallerLeaves keeps a payment going when the person closes the
// tab. A payment cut off halfway is how money gets lost track of.
func finishEvenIfCallerLeaves(ctx context.Context) (context.Context, context.CancelFunc) {
	return context.WithTimeout(context.WithoutCancel(ctx), moneyTimeout)
}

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

func (service *Service) ChargeOnce(ctx context.Context, charge OneOffCharge) (string, error) {
	account, found, err := service.store.Account(ctx, charge.HostID)
	if err != nil {
		return "", err
	}
	if !found || account.PaymentMethodID == "" {
		return "", ErrNoCard
	}
	ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), stripeTimeout)
	defer cancel()
	result, err := service.gateway.ChargeOnce(ctx, account, charge, "one-off-"+charge.Reference)
	if err != nil {
		return "", err
	}
	return result.PaymentIntentID, nil
}

func (service *Service) RefundOnce(ctx context.Context, paymentIntentID, reference string) error {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), stripeTimeout)
	defer cancel()
	return service.gateway.Refund(ctx, paymentIntentID, "one-off-refund-"+reference)
}
