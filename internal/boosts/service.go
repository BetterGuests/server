package boosts

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"strconv"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/hostbilling"
	"github.com/google/uuid"
)

const (
	renewEvery     = 10 * time.Minute
	renewBatchSize = 50
	paymentTimeout = 50 * time.Second
	// Stripe remembers a repeated charge for 24 hours. Past that, retrying a
	// renewal whose outcome is unknown could charge twice, so stop well before.
	renewalRetryWindow = 20 * time.Hour
)

type Service struct {
	store   Store
	charger Charger
	now     func() time.Time
}

func NewService(store Store, charger Charger) *Service {
	return &Service{store: store, charger: charger, now: time.Now}
}

func (service *Service) Overview(ctx context.Context, hostID uuid.UUID) (Overview, error) {
	active, err := service.store.ActiveForHost(ctx, hostID, service.now())
	if err != nil {
		return Overview{}, err
	}
	if active == nil {
		active = []Boost{}
	}
	return Overview{Tiers: Tiers(), Boosts: active}, nil
}

func (service *Service) Purchase(ctx context.Context, hostID, listingID uuid.UUID, tierKey string, autoRenew bool) (Boost, error) {
	tier, ok := TierByKey(tierKey)
	if !ok {
		return Boost{}, ErrUnknownTier
	}
	state, err := service.store.Listing(ctx, hostID, listingID)
	if err != nil {
		return Boost{}, err
	}
	if state.HostID != hostID {
		return Boost{}, ErrNotOwner
	}
	if !state.Published {
		return Boost{}, ErrNotPublished
	}
	if err := service.requireBillingReady(ctx, hostID); err != nil {
		return Boost{}, err
	}
	now := service.now()
	existing, err := service.store.ActiveForHost(ctx, hostID, now)
	if err != nil {
		return Boost{}, err
	}
	for _, boost := range existing {
		if boost.ListingID == listingID {
			return Boost{}, ErrAlreadyBoosted
		}
	}
	boost := Boost{
		ID:          uuid.New(),
		ListingID:   listingID,
		HostID:      hostID,
		Tier:        tier.Key,
		TierLevel:   tier.Level,
		PriceCents:  tier.PriceCents,
		Currency:    Currency,
		Status:      StatusActive,
		AutoRenew:   autoRenew,
		StartsAt:    now,
		EndsAt:      now.Add(Period),
		PeriodsPaid: 1,
	}
	// A closed tab must not leave the host charged without a boost.
	ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), paymentTimeout)
	defer cancel()
	reference := "boost-" + boost.ID.String()
	intent, err := service.charger.ChargeOnce(ctx, service.charge(boost, tier, reference))
	if err != nil {
		if errors.Is(err, hostbilling.ErrOutcomeUnknown) {
			slog.Error("Boost charge outcome unknown, check Stripe and refund if it was taken", "reference", reference, "host_id", hostID, "error", err)
		}
		return Boost{}, translateChargeError(err)
	}
	boost.PaymentIntentID = intent
	if err := service.store.Create(ctx, boost); err != nil {
		if refundErr := service.charger.RefundOnce(ctx, intent, reference); refundErr != nil {
			slog.Error("Refund boost after save failed", "boost_id", boost.ID, "error", refundErr)
		}
		return Boost{}, err
	}
	return boost, nil
}

func (service *Service) StopRenewing(ctx context.Context, hostID, listingID uuid.UUID) (Boost, error) {
	return service.store.SetAutoRenew(ctx, hostID, listingID, false, service.now())
}

func (service *Service) ResumeRenewing(ctx context.Context, hostID, listingID uuid.UUID) (Boost, error) {
	return service.store.SetAutoRenew(ctx, hostID, listingID, true, service.now())
}

func (service *Service) Renew(ctx context.Context) (int, error) {
	due, err := service.store.Due(ctx, renewBatchSize)
	if err != nil {
		return 0, err
	}
	for _, item := range due {
		if err := service.renewOne(ctx, item); err != nil {
			slog.Error("Renew boost", "boost_id", item.ID, "error", err)
		}
	}
	return len(due), nil
}

func (service *Service) renewOne(ctx context.Context, item DueBoost) error {
	boost, found, err := service.store.Get(ctx, item.HostID, item.ID)
	if err != nil || !found || boost.Status != StatusActive {
		return err
	}
	if !boost.AutoRenew {
		return service.store.End(ctx, boost)
	}
	if err := service.requireBillingReady(ctx, boost.HostID); errors.Is(err, ErrNoCard) || errors.Is(err, ErrOnHold) {
		return service.store.End(ctx, boost)
	} else if err != nil {
		return err
	}
	tier, ok := TierByLevel(boost.TierLevel)
	if !ok {
		return service.store.End(ctx, boost)
	}
	reference := "boost-" + boost.ID.String() + "-" + strconv.Itoa(boost.PeriodsPaid+1)
	intent, err := service.charger.ChargeOnce(ctx, service.charge(boost, tier, reference))
	if err != nil {
		if errors.Is(err, hostbilling.ErrOutcomeUnknown) && service.now().Sub(boost.EndsAt) < renewalRetryWindow {
			return fmt.Errorf("renewal left for the next run: %w", err)
		}
		slog.Warn("Boost renewal charge failed", "boost_id", boost.ID, "error", err)
		return service.store.End(ctx, boost)
	}
	return service.store.Extend(ctx, boost, nextEnd(boost.EndsAt, service.now()), intent)
}

func nextEnd(endsAt, now time.Time) time.Time {
	if endsAt.Before(now) {
		endsAt = now
	}
	return endsAt.Add(Period)
}

func (service *Service) charge(boost Boost, tier Tier, reference string) hostbilling.OneOffCharge {
	return hostbilling.OneOffCharge{
		HostID:      boost.HostID,
		AmountCents: tier.PriceCents,
		Currency:    boost.Currency,
		Description: fmt.Sprintf("Better Guests %s boost, 30 days", tier.Name),
		Reference:   reference,
	}
}

func (service *Service) requireBillingReady(ctx context.Context, hostID uuid.UUID) error {
	hasCard, err := service.charger.HasCard(ctx, hostID)
	if err != nil {
		return err
	}
	if !hasCard {
		return ErrNoCard
	}
	held, err := service.charger.OnHold(ctx, hostID)
	if err != nil {
		return err
	}
	if held {
		return ErrOnHold
	}
	return nil
}

func translateChargeError(err error) error {
	if errors.Is(err, hostbilling.ErrNoCard) {
		return ErrNoCard
	}
	return fmt.Errorf("charge boost: %w", err)
}

func (service *Service) Run(ctx context.Context) {
	ticker := time.NewTicker(renewEvery)
	defer ticker.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
			if _, err := service.Renew(ctx); err != nil {
				slog.Error("Renew boosts", "error", err)
			}
		}
	}
}
