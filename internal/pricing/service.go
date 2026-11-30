package pricing

import (
	"context"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/stays"
	"github.com/google/uuid"
)

type PricingService struct {
	store Store
	now   func() time.Time
}

func NewPricingService(store Store) *PricingService {
	return &PricingService{store: store, now: time.Now}
}

func (service *PricingService) Quote(ctx context.Context, listingID uuid.UUID, stay Dates) (Quote, error) {
	if nights := stay.nights(); nights < 1 || nights > stays.MaxNights {
		return Quote{}, ErrInvalidDates
	}
	return service.store.Quote(ctx, listingID, stay)
}

func (service *PricingService) Rates(ctx context.Context, hostID, listingID uuid.UUID, dates Dates) (Rates, error) {
	if err := dates.validRange(); err != nil {
		return Rates{}, err
	}
	return service.store.Rates(ctx, hostID, listingID, dates)
}

func (service *PricingService) SetRates(ctx context.Context, hostID, listingID uuid.UUID, change Change) (Rates, error) {
	if err := change.validRange(); err != nil {
		return Rates{}, err
	}
	if price := change.PriceCents; price != nil && (*price < minNightlyCents || *price > maxNightlyCents) {
		return Rates{}, ErrInvalidPrice
	}
	if minimum := change.MinimumNights; minimum != nil && (*minimum < 1 || *minimum > stays.MaxNights) {
		return Rates{}, ErrInvalidMinimum
	}
	timeZone, err := service.store.TimeZone(ctx, hostID, listingID)
	if err != nil {
		return Rates{}, err
	}
	today, err := stays.DateIn(service.now(), timeZone)
	if err != nil {
		return Rates{}, err
	}
	if change.From.Before(today) {
		return Rates{}, ErrPastDates
	}
	if change.To.After(today.AddDate(0, 0, furthestNightsAhead)) {
		return Rates{}, ErrRangeTooLong
	}
	if err := service.store.SetRates(ctx, hostID, listingID, change); err != nil {
		return Rates{}, err
	}
	return service.store.Rates(ctx, hostID, listingID, change.Dates)
}

func (dates Dates) nights() int {
	return int(dates.To.Sub(dates.From) / (24 * time.Hour))
}

func (dates Dates) validRange() error {
	switch nights := dates.nights(); {
	case nights < 1:
		return ErrInvalidDates
	case nights > maxRangeNights:
		return ErrRangeTooLong
	}
	return nil
}
