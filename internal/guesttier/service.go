package guesttier

import (
	"context"
	"fmt"

	"github.com/google/uuid"
)

type GuestTierService struct {
	store    FactsStore
	verified VerificationChecker
}

func NewGuestTierService(store FactsStore, verified VerificationChecker) *GuestTierService {
	return &GuestTierService{store: store, verified: verified}
}

func (service *GuestTierService) TierOf(ctx context.Context, guestID uuid.UUID) (Tier, error) {
	facts, err := service.store.Facts(ctx, guestID)
	if err != nil {
		return New, fmt.Errorf("load guest tier facts: %w", err)
	}
	_, current, err := service.verified.CurrentVerificationID(ctx, guestID)
	if err != nil {
		return New, fmt.Errorf("check guest verification: %w", err)
	}
	facts.IDVerified = current
	return TierFor(facts), nil
}

func TierFor(facts Facts) Tier {
	if facts.Banned || !facts.IDVerified || facts.CompletedStays < goodMinimumStays || hasBadSignal(facts) {
		return New
	}
	if qualifiesForTop(facts) {
		return Top
	}
	if qualifiesForGreat(facts) {
		return Great
	}
	return Good
}

func hasBadSignal(facts Facts) bool {
	lowRating := facts.ReviewCount > 0 && facts.AverageRating < lowestAcceptableAverage
	return lowRating || facts.RecentCancellations >= tooManyRecentCancellation
}

func qualifiesForGreat(facts Facts) bool {
	return facts.CompletedStays >= greatMinimumStays &&
		facts.ReviewCount >= greatMinimumReviews &&
		facts.AverageRating >= greatMinimumAverage &&
		facts.RecentCancellations == 0
}

func qualifiesForTop(facts Facts) bool {
	return facts.CompletedStays >= topMinimumStays &&
		facts.ReviewCount >= topMinimumReviews &&
		facts.AverageRating >= topMinimumAverage &&
		facts.RecentCancellations == 0
}
