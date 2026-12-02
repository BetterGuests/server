package listings

import (
	"context"
	"fmt"
	"log/slog"
	"strconv"
	"strings"
	"time"
)

const (
	DefaultPurgeDays = 180
	MinimumPurgeDays = 30
	purgeInterval    = 6 * time.Hour
	purgeBatch       = 50
	purgeDaysSetting = "LISTING_PURGE_DAYS"
)

type ListingPurgeStore interface {
	PurgeArchived(ctx context.Context, graceDays, batch int) (int, error)
}

type PurgeJob struct {
	store     ListingPurgeStore
	graceDays int
}

func NewPurgeJob(store ListingPurgeStore, graceDays int) *PurgeJob {
	return &PurgeJob{store: store, graceDays: graceDays}
}

func PurgeDaysFrom(lookup func(string) string) (int, error) {
	value := strings.TrimSpace(lookup(purgeDaysSetting))
	if value == "" {
		return DefaultPurgeDays, nil
	}
	days, err := strconv.Atoi(value)
	if err != nil || days < MinimumPurgeDays {
		return 0, fmt.Errorf("%s must be a whole number of days, at least %d", purgeDaysSetting, MinimumPurgeDays)
	}
	return days, nil
}

func (job *PurgeJob) RunOnce(ctx context.Context) (int, error) {
	total := 0
	for ctx.Err() == nil {
		purged, err := job.store.PurgeArchived(ctx, job.graceDays, purgeBatch)
		if err != nil {
			return total, err
		}
		total += purged
		if purged < purgeBatch {
			break
		}
	}
	return total, nil
}

func (job *PurgeJob) Run(ctx context.Context) {
	ticker := time.NewTicker(purgeInterval)
	defer ticker.Stop()
	for {
		purged, err := job.RunOnce(ctx)
		if err != nil && ctx.Err() == nil {
			slog.Error("Removed listing cleanup failed", "error", err)
		}
		if purged > 0 {
			slog.Info("removed listings cleared of photos and address", "listings", purged)
		}
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
	}
}
