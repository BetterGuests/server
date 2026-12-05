package manualid

import (
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

const maxRequestBodyBytes = 1 << 10

type HTTPHandler struct{ service *Service }

func NewHTTPHandler(service *Service) *HTTPHandler { return &HTTPHandler{service: service} }

// Ask: POST /api/v1/identity/manual-check {"issuer":"NH"}.
func (handler *HTTPHandler) Ask(w http.ResponseWriter, r *http.Request) {
	accountID, ok := signedIn(w, r)
	if !ok {
		return
	}
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxRequestBodyBytes))
	decoder.DisallowUnknownFields()
	var body struct {
		Issuer string `json:"issuer"`
	}
	if err := decoder.Decode(&body); err != nil || decoder.Decode(&struct{}{}) != io.EOF {
		writeError(w, http.StatusBadRequest, "invalid JSON request")
		return
	}
	if err := handler.service.Ask(r.Context(), accountID, body.Issuer); err != nil {
		fail(w, err)
		return
	}
	writeJSON(w, http.StatusAccepted, map[string]string{"status": "requested"})
}

// Open: GET /api/v1/admin/identity/manual-checks.
func (handler *HTTPHandler) Open(w http.ResponseWriter, r *http.Request) {
	adminID, ok := signedIn(w, r)
	if !ok {
		return
	}
	open, err := handler.service.Open(r.Context(), adminID)
	if err != nil {
		fail(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string][]Request{"requests": open})
}

// Verify: POST /api/v1/admin/identity/manual-checks/{account_id}/verify.
func (handler *HTTPHandler) Verify(w http.ResponseWriter, r *http.Request) {
	adminID, ok := signedIn(w, r)
	if !ok {
		return
	}
	accountID, err := uuid.Parse(r.PathValue("account_id"))
	if err != nil {
		writeError(w, http.StatusNotFound, ErrNotFound.Error())
		return
	}
	if err := handler.service.Verify(r.Context(), adminID, accountID); err != nil {
		fail(w, err)
		return
	}
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusNoContent)
}

func signedIn(w http.ResponseWriter, r *http.Request) (uuid.UUID, bool) {
	accountID, ok := accounts.UserID(r.Context())
	if !ok {
		writeError(w, http.StatusUnauthorized, "authentication required")
	}
	return accountID, ok
}

func fail(w http.ResponseWriter, err error) {
	switch {
	case errors.Is(err, ErrNotPassportOnly):
		writeError(w, http.StatusBadRequest, ErrNotPassportOnly.Error())
	case errors.Is(err, ErrNotFound):
		writeError(w, http.StatusNotFound, ErrNotFound.Error())
	default:
		slog.Error("Manual ID check request", "error", err)
		writeError(w, http.StatusInternalServerError, "something went wrong")
	}
}

func writeJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}

func writeError(w http.ResponseWriter, status int, message string) {
	writeJSON(w, status, map[string]string{"error": message})
}
