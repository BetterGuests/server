package testskip

import (
	"context"
	"time"

	"github.com/google/uuid"
)

type Stage string

const (
	StageArrival  Stage = "arrival"
	StageCheckout Stage = "checkout"
	StageReviews  Stage = "reviews"
	StagePayout   Stage = "payout"
)

const (
	EnabledVariable     = "TEST_TIME_SKIP"
	statusConfirmed     = "confirmed"
	statusCompleted     = "completed"
	defaultCheckOutTime = "11:00"
	checkOutNotice      = 2 * time.Hour
	daysUntilPayout     = 6
	maxRequestBodyBytes = 1 << 10
)

type Booking struct {
	Status   string
	Nights   int
	TimeZone string
}

type Move struct {
	StartsOn     time.Time
	EndsOn       time.Time
	CheckOutTime string
}

type Store interface {
	Booking(ctx context.Context, memberID, bookingID uuid.UUID) (Booking, error)
	Move(ctx context.Context, memberID, bookingID uuid.UUID, move Move) error
}

type StayCompleter interface {
	CompleteFinished(ctx context.Context) (int, error)
}

type Skipper interface {
	Stages(ctx context.Context, memberID, bookingID uuid.UUID) ([]Stage, error)
	Skip(ctx context.Context, memberID, bookingID uuid.UUID, stage Stage) error
}
