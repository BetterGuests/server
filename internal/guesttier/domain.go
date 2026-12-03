package guesttier

import (
	"context"

	"github.com/google/uuid"
)

type Tier string

const (
	New   Tier = "new"
	Good  Tier = "good"
	Great Tier = "great"
	Top   Tier = "top"
)

const (
	goodMinimumStays          = 1
	greatMinimumStays         = 3
	greatMinimumReviews       = 2
	greatMinimumAverage       = 4.5
	topMinimumStays           = 8
	topMinimumReviews         = 2
	topMinimumAverage         = 4.8
	lowestAcceptableAverage   = 3.0
	tooManyRecentCancellation = 3
)

type Facts struct {
	IDVerified          bool
	Banned              bool
	CompletedStays      int
	ReviewCount         int
	AverageRating       float64
	RecentCancellations int
}

type FactsStore interface {
	Facts(ctx context.Context, guestID uuid.UUID) (Facts, error)
}

type VerificationChecker interface {
	CurrentVerificationID(ctx context.Context, accountID uuid.UUID) (uuid.UUID, bool, error)
}
