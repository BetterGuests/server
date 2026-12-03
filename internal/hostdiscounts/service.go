package hostdiscounts

import (
	"context"

	"github.com/BetterGuests/BetterGuests-Server/internal/guesttier"
	"github.com/google/uuid"
)

type HostDiscountService struct {
	store Store
	tiers TierResolver
}

func NewHostDiscountService(store Store, tiers TierResolver) *HostDiscountService {
	return &HostDiscountService{store: store, tiers: tiers}
}

func (service *HostDiscountService) Tiers(ctx context.Context, hostID uuid.UUID) (Settings, error) {
	stored, err := service.store.Percents(ctx, hostID, hostID)
	if err != nil {
		return Settings{}, err
	}
	return settingsFrom(withDefaults(stored)), nil
}

func (service *HostDiscountService) SetTiers(ctx context.Context, hostID uuid.UUID, changes []TierChange) (Settings, error) {
	percents, err := validateChanges(changes)
	if err != nil {
		return Settings{}, err
	}
	if err := service.store.Replace(ctx, hostID, percents); err != nil {
		return Settings{}, err
	}
	return settingsFrom(percents), nil
}

func (service *HostDiscountService) GuestDiscount(ctx context.Context, guestID, listingID uuid.UUID) (string, int, error) {
	tier, err := service.tiers.TierOf(ctx, guestID)
	if err != nil {
		return "", 0, err
	}
	hostID, found, err := service.store.ListingHost(ctx, guestID, listingID)
	if err != nil {
		return "", 0, err
	}
	if !found || hostID == guestID {
		return string(tier), 0, nil
	}
	stored, err := service.store.Percents(ctx, guestID, hostID)
	if err != nil {
		return "", 0, err
	}
	return string(tier), withDefaults(stored)[tier], nil
}

func (service *HostDiscountService) ListingPercents(ctx context.Context, guestID uuid.UUID) (map[uuid.UUID]int, error) {
	tier, err := service.tiers.TierOf(ctx, guestID)
	if err != nil {
		return nil, err
	}
	hosts, err := service.store.PublishedHosts(ctx, guestID)
	if err != nil {
		return nil, err
	}
	percentByHost := map[uuid.UUID]int{}
	percents := map[uuid.UUID]int{}
	for listingID, hostID := range hosts {
		if hostID == guestID {
			continue
		}
		percent, known := percentByHost[hostID]
		if !known {
			stored, err := service.store.Percents(ctx, guestID, hostID)
			if err != nil {
				return nil, err
			}
			percent = withDefaults(stored)[tier]
			percentByHost[hostID] = percent
		}
		if percent > 0 {
			percents[listingID] = percent
		}
	}
	return percents, nil
}

func (service *HostDiscountService) PercentFor(ctx context.Context, guestID, listingID uuid.UUID) (int, error) {
	_, percent, err := service.GuestDiscount(ctx, guestID, listingID)
	return percent, err
}

func withDefaults(stored map[guesttier.Tier]int) map[guesttier.Tier]int {
	percents := make(map[guesttier.Tier]int, len(OrderedTiers))
	for _, tier := range OrderedTiers {
		percents[tier] = DefaultPercents[tier]
		if percent, ok := stored[tier]; ok {
			percents[tier] = percent
		}
	}
	return percents
}

func settingsFrom(percents map[guesttier.Tier]int) Settings {
	settings := Settings{Tiers: make([]TierSetting, 0, len(OrderedTiers)), MaxPercent: MaxPercent}
	for _, tier := range OrderedTiers {
		settings.Tiers = append(settings.Tiers, TierSetting{Tier: string(tier), Label: tierLabels[tier], Percent: percents[tier]})
	}
	return settings
}

func validateChanges(changes []TierChange) (map[guesttier.Tier]int, error) {
	if len(changes) != len(OrderedTiers) {
		return nil, ErrInvalidTiers
	}
	percents := make(map[guesttier.Tier]int, len(OrderedTiers))
	for _, change := range changes {
		tier := guesttier.Tier(change.Tier)
		if _, known := DefaultPercents[tier]; !known {
			return nil, ErrInvalidTiers
		}
		if _, repeated := percents[tier]; repeated {
			return nil, ErrInvalidTiers
		}
		if change.Percent < 0 || change.Percent > MaxPercent {
			return nil, ErrInvalidPercent
		}
		percents[tier] = change.Percent
	}
	return percents, nil
}
