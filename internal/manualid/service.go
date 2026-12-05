package manualid

import (
	"context"
	"fmt"
	"log/slog"
	"strings"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/identity"
	"github.com/google/uuid"
)

type Service struct {
	store  Store
	passes PassRecorder
	admins AdminChecker
	emails EmailLookup
	now    func() time.Time
}

func NewService(store Store, passes PassRecorder, admins AdminChecker, emails EmailLookup) *Service {
	return &Service{store: store, passes: passes, admins: admins, emails: emails, now: time.Now}
}

// Ask records a guest's request. Asking again changes nothing.
func (service *Service) Ask(ctx context.Context, accountID uuid.UUID, issuer string) error {
	issuer = strings.ToUpper(strings.TrimSpace(issuer))
	if !identity.PassportOnly(issuer) {
		return ErrNotPassportOnly
	}
	if err := service.store.Request(ctx, accountID, issuer, service.now().UTC()); err != nil {
		return fmt.Errorf("request manual ID check: %w", err)
	}
	slog.Info("Manual ID check requested", "account_id", accountID, "issuer", issuer)
	return nil
}

// Open lists requests the team hasn't verified, with each guest's verified
// email so the team can set up the call. Team only.
func (service *Service) Open(ctx context.Context, adminID uuid.UUID) ([]Request, error) {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return nil, err
	}
	open, err := service.store.Open(ctx, adminID)
	if err != nil {
		return nil, fmt.Errorf("list manual ID checks: %w", err)
	}
	for i := range open {
		email, err := service.emails.VerifiedEmail(ctx, open[i].AccountID)
		if err != nil {
			slog.Warn("Manual ID check email lookup", "account_id", open[i].AccountID, "error", err)
			continue
		}
		open[i].Email = email
	}
	return open, nil
}

// Verify records a pass for a guest the team checked on a live call, then
// closes the request. Team only, and only for an open request.
func (service *Service) Verify(ctx context.Context, adminID, accountID uuid.UUID) error {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return err
	}
	open, err := service.store.Open(ctx, adminID)
	if err != nil {
		return fmt.Errorf("list manual ID checks: %w", err)
	}
	if !contains(open, accountID) {
		return ErrNotFound
	}
	at := service.now().UTC()
	reference := PassPrefix + strings.ReplaceAll(uuid.NewString(), "-", "")
	if err := service.passes.RecordPass(ctx, accountID, reference, at); err != nil {
		return fmt.Errorf("record manual ID pass: %w", err)
	}
	if err := service.store.MarkVerified(ctx, adminID, accountID, at); err != nil {
		return fmt.Errorf("close manual ID check: %w", err)
	}
	slog.Info("Manual ID check passed on a live call", "account_id", accountID, "admin_id", adminID, "reference", reference)
	return nil
}

func (service *Service) requireAdmin(ctx context.Context, accountID uuid.UUID) error {
	admin, err := service.admins.IsAdmin(ctx, accountID)
	if err != nil {
		return fmt.Errorf("check admin: %w", err)
	}
	if !admin {
		return ErrNotFound
	}
	return nil
}

func contains(requests []Request, accountID uuid.UUID) bool {
	for _, request := range requests {
		if request.AccountID == accountID {
			return true
		}
	}
	return false
}
