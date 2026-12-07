package agentoauth

import (
	"context"
	"fmt"
	"log/slog"
	"time"
)

const (
	cleanupInterval    = time.Hour
	expiredCodeKept    = 24 * time.Hour
	expiredTokenKept   = 60 * 24 * time.Hour
	unusedClientKept   = 30 * 24 * time.Hour
	deleteExpiredCodes = `DELETE FROM app.oauth_codes WHERE expires_at < $1`
	deleteOldTokens    = `DELETE FROM app.oauth_tokens WHERE expires_at < $1`
	deleteUnusedApps   = `DELETE FROM app.oauth_clients c WHERE c.created_at < $1
		AND NOT EXISTS (SELECT 1 FROM app.oauth_tokens t WHERE t.client_id = c.id)
		AND NOT EXISTS (SELECT 1 FROM app.oauth_codes o WHERE o.client_id = c.id)`
)

func (s *PostgresStore) Cleanup(ctx context.Context, now time.Time) (int64, error) {
	var removed int64
	for _, step := range []struct {
		query  string
		before time.Time
	}{
		{deleteExpiredCodes, now.Add(-expiredCodeKept)},
		{deleteOldTokens, now.Add(-expiredTokenKept)},
		{deleteUnusedApps, now.Add(-unusedClientKept)},
	} {
		tag, err := s.DB.Exec(ctx, step.query, step.before)
		if err != nil {
			return removed, fmt.Errorf("clean up agent sign-ins: %w", err)
		}
		removed += tag.RowsAffected()
	}
	return removed, nil
}

type CleanupJob struct{ store *PostgresStore }

func NewCleanupJob(store *PostgresStore) *CleanupJob { return &CleanupJob{store: store} }

func (job *CleanupJob) Run(ctx context.Context) {
	ticker := time.NewTicker(cleanupInterval)
	defer ticker.Stop()
	for {
		removed, err := job.store.Cleanup(ctx, time.Now())
		if err != nil && ctx.Err() == nil {
			slog.Error("Agent sign-in cleanup failed", "error", err)
		}
		if removed > 0 {
			slog.Info("old agent sign-ins removed", "rows", removed)
		}
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
	}
}
