package identity

import (
	"context"
	"log/slog"
	"time"

	"github.com/google/uuid"
)

// WorkerStore is the cross-account part of the store, used only by the
// worker through security-definer functions.
type WorkerStore interface {
	CloseStale(ctx context.Context, reviewLimit time.Duration) (int, error)
	DocumentsToDelete(ctx context.Context, batch int) ([]DeletionCandidate, error)
	MarkDeleted(ctx context.Context, documentID uuid.UUID) error
}

// auditPurger is optional: stores that keep an audit trail trim it.
type auditPurger interface {
	PurgeAudit(ctx context.Context, keep time.Duration) (int, error)
}

// DefaultAuditRetention keeps audit events for 1 year, the minimum the
// database allows (shortest reasonable default; pending
// counsel, docs/identity/DATA_RETENTION.md).
const DefaultAuditRetention = 365 * 24 * time.Hour

// nonceForgetter is optional: stores that keep request nonces drop old ones
// on each run.
type nonceForgetter interface {
	ForgetOldNonces(ctx context.Context) (int, error)
}

const (
	WorkerInterval   = 5 * time.Minute
	deletionBatch    = 100
	maxBatchesPerRun = 20
)

type faceScoreEraser interface {
	EraseFaceScores(ctx context.Context) (int, error)
}

// Worker expires stale sessions and deletes the photos of finished ones.
// A photo is marked deleted only after the bucket confirms removal, so a
// failed delete is retried on the next run.
type Worker struct {
	store       WorkerStore
	objects     Objects
	reviewLimit time.Duration
	auditKeep   time.Duration
	wake        chan struct{}
}

func (worker *Worker) Wake() {
	select {
	case worker.wake <- struct{}{}:
	default:
	}
}

// WithAuditRetention sets how long audit events are kept (at least a year).
func (worker *Worker) WithAuditRetention(keep time.Duration) *Worker {
	worker.auditKeep = keep
	return worker
}

func NewWorker(store WorkerStore, objects Objects, reviewLimit time.Duration) *Worker {
	if reviewLimit <= 0 {
		reviewLimit = DefaultReviewLimit
	}
	return &Worker{store: store, objects: objects, reviewLimit: reviewLimit, auditKeep: DefaultAuditRetention, wake: make(chan struct{}, 1)}
}

// RunReport is logged after each run and feeds the Railway alerts.
type RunReport struct {
	Closed        int
	Deleted       int
	FailedDeletes int
}

func (worker *Worker) RunOnce(ctx context.Context) (RunReport, error) {
	var report RunReport
	closed, err := worker.store.CloseStale(ctx, worker.reviewLimit)
	if err != nil {
		return report, err
	}
	report.Closed = closed
	if purger, ok := worker.store.(auditPurger); ok {
		if _, err := purger.PurgeAudit(ctx, worker.auditKeep); err != nil {
			return report, err
		}
	}
	if forgetter, ok := worker.store.(nonceForgetter); ok {
		if _, err := forgetter.ForgetOldNonces(ctx); err != nil {
			return report, err
		}
	}
	if worker.objects == nil {
		return report, ErrStorageNotSetUp
	}
	for range maxBatchesPerRun {
		candidates, err := worker.store.DocumentsToDelete(ctx, deletionBatch)
		if err != nil {
			return report, err
		}
		progress := 0
		for _, candidate := range candidates {
			if err := worker.objects.Remove(ctx, candidate.ObjectKey); err != nil {
				report.FailedDeletes++
				continue
			}
			if err := worker.store.MarkDeleted(ctx, candidate.DocumentID); err != nil {
				report.FailedDeletes++
				continue
			}
			report.Deleted++
			progress++
		}
		if len(candidates) < deletionBatch || progress == 0 {
			break
		}
	}
	if eraser, ok := worker.store.(faceScoreEraser); ok {
		if _, err := eraser.EraseFaceScores(ctx); err != nil {
			return report, err
		}
	}
	return report, nil
}

// Run repeats RunOnce until ctx ends. Failed deletions are logged at error
// level, which the monitoring alert in RAILWAY_DEPLOYMENT.md watches for.
func (worker *Worker) Run(ctx context.Context) {
	ticker := time.NewTicker(WorkerInterval)
	defer ticker.Stop()
	for {
		report, err := worker.RunOnce(ctx)
		switch {
		case err != nil:
			slog.Error("ID document cleanup failed", "error_kind", errorKind(err))
		case report.FailedDeletes > 0:
			slog.Error("ID documents could not be deleted", "failed", report.FailedDeletes, "deleted", report.Deleted)
		case report.Closed > 0 || report.Deleted > 0:
			slog.Info("ID document cleanup", "closed_sessions", report.Closed, "deleted", report.Deleted)
		}
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		case <-worker.wake:
		}
	}
}
