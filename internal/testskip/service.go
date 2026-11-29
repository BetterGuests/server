package testskip

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"slices"
	"strings"
	"time"

	"github.com/google/uuid"
)

var (
	ErrNotTestBooking   = errors.New("that booking cannot be skipped ahead")
	ErrStageUnavailable = errors.New("the host has to approve and the payment has to clear before you can skip to that step")
	ErrDatesTaken       = errors.New("another booking on this listing covers those dates, so use a different test listing")
	ErrLiveKey          = errors.New(EnabledVariable + " only works with a Stripe test key")
)

var testKeyPrefixes = []string{"sk_test_", "rk_test_"}

func Enabled(lookup func(string) string, stripeKey string) (bool, error) {
	if strings.TrimSpace(lookup(EnabledVariable)) != "true" {
		return false, nil
	}
	for _, prefix := range testKeyPrefixes {
		if strings.HasPrefix(stripeKey, prefix) {
			return true, nil
		}
	}
	return false, ErrLiveKey
}

type TimeSkipService struct {
	store Store
	stays StayCompleter
	now   func() time.Time
}

func NewTimeSkipService(store Store, stays StayCompleter) *TimeSkipService {
	return &TimeSkipService{store: store, stays: stays, now: time.Now}
}

func (service *TimeSkipService) Stages(ctx context.Context, memberID, bookingID uuid.UUID) ([]Stage, error) {
	booking, err := service.store.Booking(ctx, memberID, bookingID)
	if err != nil {
		return nil, fmt.Errorf("read test booking: %w", err)
	}
	return stagesFor(booking.Status), nil
}

func (service *TimeSkipService) Skip(ctx context.Context, memberID, bookingID uuid.UUID, stage Stage) error {
	booking, err := service.store.Booking(ctx, memberID, bookingID)
	if err != nil {
		return fmt.Errorf("read test booking: %w", err)
	}
	if !slices.Contains(stagesFor(booking.Status), stage) {
		return ErrStageUnavailable
	}
	move, err := moveTo(stage, booking, service.now())
	if err != nil {
		return err
	}
	if err := service.store.Move(ctx, memberID, bookingID, move); err != nil {
		return fmt.Errorf("move test booking: %w", err)
	}
	slog.Info("Test booking skipped ahead", "booking_id", bookingID, "stage", stage, "account_id", memberID)
	if _, err := service.stays.CompleteFinished(ctx); err != nil {
		slog.Error("Complete stays after a time skip", "booking_id", bookingID, "error", err)
	}
	return nil
}

func stagesFor(status string) []Stage {
	switch status {
	case statusConfirmed:
		return []Stage{StageArrival, StageCheckout, StageReviews, StagePayout}
	case statusCompleted:
		return []Stage{StageReviews, StagePayout}
	default:
		return []Stage{}
	}
}

func moveTo(stage Stage, booking Booking, now time.Time) (Move, error) {
	location, err := time.LoadLocation(booking.TimeZone)
	if err != nil {
		return Move{}, fmt.Errorf("load time zone %q: %w", booking.TimeZone, err)
	}
	local := now.In(location)
	move := Move{CheckOutTime: defaultCheckOutTime}
	switch stage {
	case StageArrival:
		move.StartsOn = dateOf(local).AddDate(0, 0, -1)
		move.EndsOn = move.StartsOn.AddDate(0, 0, max(booking.Nights, 2))
	case StageCheckout:
		closing := local.Add(checkOutNotice)
		move.EndsOn = dateOf(closing)
		move.StartsOn = move.EndsOn.AddDate(0, 0, -booking.Nights)
		move.CheckOutTime = closing.Format("15:04")
	case StageReviews:
		move.EndsOn = dateOf(local).AddDate(0, 0, -1)
		move.StartsOn = move.EndsOn.AddDate(0, 0, -booking.Nights)
	case StagePayout:
		move.EndsOn = dateOf(local).AddDate(0, 0, -daysUntilPayout)
		move.StartsOn = move.EndsOn.AddDate(0, 0, -booking.Nights)
	default:
		return Move{}, ErrStageUnavailable
	}
	return move, nil
}

func dateOf(moment time.Time) time.Time {
	year, month, day := moment.Date()
	return time.Date(year, month, day, 0, 0, 0, 0, time.UTC)
}
