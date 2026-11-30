package verification

import (
	"context"
	"encoding/json"
	"log/slog"
	"net/http"
	"time"

	"github.com/google/uuid"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
)

type IDDeleter interface {
	DeleteIDData(ctx context.Context, accountID uuid.UUID) (DeletionResult, error)
}

type HTTPHandler struct {
	status   StatusReader
	deletion IDDeleter
}

func NewHTTPHandler(status StatusReader, deletion IDDeleter) *HTTPHandler {
	return &HTTPHandler{status: status, deletion: deletion}
}

func (handler *HTTPHandler) DeleteIDData(w http.ResponseWriter, r *http.Request) {
	accountID, ok := accounts.UserID(r.Context())
	if !ok {
		writeError(w, http.StatusUnauthorized, "authentication required")
		return
	}
	if handler.deletion == nil {
		writeError(w, http.StatusNotFound, "ID data deletion is not available")
		return
	}
	result, err := handler.deletion.DeleteIDData(r.Context(), accountID)
	if err != nil {
		slog.Error("Delete ID data", "error", err)
		writeError(w, http.StatusInternalServerError, "could not delete ID data")
		return
	}
	writePrivateJSON(w, result)
}

func (handler *HTTPHandler) GetStatus(w http.ResponseWriter, r *http.Request) {
	accountID, ok := accounts.UserID(r.Context())
	if !ok {
		writeError(w, http.StatusUnauthorized, "authentication required")
		return
	}
	if handler.status == nil {
		writeError(w, http.StatusNotFound, "status is not available")
		return
	}
	attempts, err := handler.status.Attempts(r.Context(), accountID)
	if err != nil {
		slog.Error("Verification status", "error", err)
		writeError(w, http.StatusInternalServerError, "could not read verification status")
		return
	}
	writePrivateJSON(w, summarize(attempts, time.Now()))
}

func writePrivateJSON(w http.ResponseWriter, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusOK)
	_ = json.NewEncoder(w).Encode(body)
}

func writeError(w http.ResponseWriter, status int, message string) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]string{"error": message})
}
