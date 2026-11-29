package accountdeletion

import (
	"encoding/json"
	"errors"
	"log/slog"
	"net/http"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

type HTTPHandler struct {
	deleter Deleter
}

func NewHTTPHandler(deleter Deleter) *HTTPHandler {
	return &HTTPHandler{deleter: deleter}
}

func (handler *HTTPHandler) Preview(w http.ResponseWriter, r *http.Request) {
	accountID, ok := authenticated(w, r)
	if !ok {
		return
	}
	preview, err := handler.deleter.Preview(r.Context(), accountID)
	if err != nil {
		slog.Error("Preview account deletion", "error", err)
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "could not check your account"})
		return
	}
	writeJSON(w, http.StatusOK, preview)
}

func (handler *HTTPHandler) Delete(w http.ResponseWriter, r *http.Request) {
	accountID, ok := authenticated(w, r)
	if !ok {
		return
	}
	preview, err := handler.deleter.Delete(r.Context(), accountID)
	switch {
	case errors.Is(err, ErrBlocked):
		writeJSON(w, http.StatusConflict, map[string]any{"error": ErrBlocked.Error(), "code": blockedCode, "blockers": preview.Blockers})
	case errors.Is(err, ErrTurnedOff):
		writeJSON(w, http.StatusForbidden, map[string]string{"error": ErrTurnedOff.Error()})
	case err != nil:
		slog.Error("Delete account", "account_id", accountID, "error", err)
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "could not delete your account"})
	default:
		w.WriteHeader(http.StatusNoContent)
	}
}

func authenticated(w http.ResponseWriter, r *http.Request) (uuid.UUID, bool) {
	accountID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
	}
	return accountID, ok
}

func writeJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}
