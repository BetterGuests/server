package verification

import (
	"context"
	"fmt"
	"log/slog"
	"time"
)

const (
	recheckInterval     = 15 * time.Minute
	recheckBatch        = 50
	recheckLookupLimit  = 10 * time.Second
	recheckPauseBetween = 250 * time.Millisecond
)

type RecheckService struct {
	store        RecheckStore
	reader       InquiryReader
	verification *VerificationService
	pause        time.Duration
}

func NewRecheckService(store RecheckStore, reader InquiryReader, verification *VerificationService) *RecheckService {
	return &RecheckService{store: store, reader: reader, verification: verification, pause: recheckPauseBetween}
}

func (service *RecheckService) RunOnce(ctx context.Context) error {
	waiting, err := service.store.InquiriesToRecheck(ctx, recheckBatch)
	if err != nil {
		return err
	}
	for index, item := range waiting {
		if index > 0 {
			select {
			case <-ctx.Done():
			case <-time.After(service.pause):
			}
		}
		if ctx.Err() != nil {
			return ctx.Err()
		}
		if err := service.recheck(ctx, item); err != nil {
			slog.Warn("Recheck ID check with Persona", "inquiry_id", item.InquiryID, "error", err)
		}
		if err := service.store.MarkRechecked(ctx, item.InquiryID); err != nil {
			return fmt.Errorf("record recheck of %s: %w", item.InquiryID, err)
		}
	}
	return nil
}

func (service *RecheckService) recheck(ctx context.Context, item UnsettledInquiry) error {
	lookupCtx, cancel := context.WithTimeout(ctx, recheckLookupLimit)
	defer cancel()
	snapshot, err := service.reader.GetInquiry(lookupCtx, item.InquiryID)
	if err != nil {
		return err
	}
	if snapshotStatus(snapshot) == item.Status {
		return nil
	}
	_, err = service.verification.applySnapshot(ctx, item.AccountID, snapshot)
	return err
}

func (service *RecheckService) runCycle(ctx context.Context) {
	if err := service.RunOnce(ctx); err != nil && ctx.Err() == nil {
		slog.Error("ID recheck cycle stopped and will retry", "error", err)
	}
}

func (service *RecheckService) Run(ctx context.Context) {
	service.runCycle(ctx)
	ticker := time.NewTicker(recheckInterval)
	defer ticker.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
			service.runCycle(ctx)
		}
	}
}
