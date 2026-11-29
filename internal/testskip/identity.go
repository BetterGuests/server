package testskip

import (
	"context"
	"fmt"
	"log/slog"
	"net/http"
	"strings"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/verification"
	"github.com/google/uuid"
)

type PassRecorder interface {
	Create(ctx context.Context, record verification.Verification) error
	Complete(ctx context.Context, completion verification.Completion, judge verification.Judge) ([]verification.ReviewReason, error)
}

type IDSkipper interface {
	Skip(ctx context.Context, accountID uuid.UUID) error
}

type IDSkipService struct {
	passes PassRecorder
	now    func() time.Time
}

func NewIDSkipService(passes PassRecorder) *IDSkipService {
	return &IDSkipService{passes: passes, now: time.Now}
}

func (service *IDSkipService) Skip(ctx context.Context, accountID uuid.UUID) error {
	now := service.now().UTC()
	inquiryID := verification.TestInquiryPrefix + strings.ReplaceAll(uuid.NewString(), "-", "")
	err := service.passes.Create(ctx, verification.Verification{
		ID:               uuid.New(),
		AccountID:        accountID,
		PersonaInquiryID: inquiryID,
		Status:           verification.StatusCreated,
		CreatedAt:        now,
		UpdatedAt:        now,
	})
	if err != nil {
		return fmt.Errorf("record the test ID check: %w", err)
	}
	completion := verification.Completion{AccountID: accountID, InquiryID: inquiryID, OccurredAt: now}
	if _, err := service.passes.Complete(ctx, completion, holdNothing); err != nil {
		return fmt.Errorf("pass the test ID check: %w", err)
	}
	slog.Warn("ID check skipped for testing", "account_id", accountID, "inquiry_id", inquiryID)
	return nil
}

func holdNothing(verification.History) []verification.ReviewReason { return nil }

type IDSkipHTTPHandler struct {
	skipper IDSkipper
}

func NewIDSkipHTTPHandler(skipper IDSkipper) *IDSkipHTTPHandler {
	return &IDSkipHTTPHandler{skipper: skipper}
}

func (handler *IDSkipHTTPHandler) Available(w http.ResponseWriter, r *http.Request) {
	if _, ok := signedInAccount(w, r); ok {
		noContent(w)
	}
}

func (handler *IDSkipHTTPHandler) Skip(w http.ResponseWriter, r *http.Request) {
	accountID, ok := signedInAccount(w, r)
	if !ok {
		return
	}
	if err := handler.skipper.Skip(r.Context(), accountID); err != nil {
		slog.Error("ID skip request", "error", err)
		writeError(w, http.StatusInternalServerError, "something went wrong")
		return
	}
	noContent(w)
}

func signedInAccount(w http.ResponseWriter, r *http.Request) (uuid.UUID, bool) {
	accountID, ok := accounts.UserID(r.Context())
	if !ok {
		writeError(w, http.StatusUnauthorized, "authentication required")
	}
	return accountID, ok
}

func noContent(w http.ResponseWriter) {
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusNoContent)
}
