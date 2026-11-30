package verification

import (
	"context"
	"time"

	"github.com/google/uuid"
)

type Status string

const (
	StatusCreated     Status = "created"
	StatusPending     Status = "pending"
	StatusNeedsReview Status = "needs_review"
	StatusCompleted   Status = "completed"
	StatusFailed      Status = "failed"
	StatusDeclined    Status = "declined"
	StatusExpired     Status = "expired"
)

const StatusStale = "stale"

const TestPassPrefix = "test_skip_"

type ReviewState string

const (
	ReviewPending  ReviewState = "pending"
	ReviewCleared  ReviewState = "cleared"
	ReviewRejected ReviewState = "rejected"
)

type Attempt struct {
	Status      Status
	Review      ReviewState
	Revoked     bool
	CompletedAt time.Time
}

type IDName struct {
	First  string
	Middle string
	Last   string
	Suffix string
}

type StatusResponse struct {
	Status   string `json:"status"`
	Verified bool   `json:"verified"`
}

type StatusReader interface {
	Attempts(ctx context.Context, accountID uuid.UUID) ([]Attempt, error)
}
