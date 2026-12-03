package hostbilling

import (
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
)

const maxRequestBytes = 4 << 10

type HTTPHandler struct{ service *Service }

func NewHTTPHandler(service *Service) *HTTPHandler { return &HTTPHandler{service: service} }

func (handler *HTTPHandler) Summary(w http.ResponseWriter, r *http.Request) {
	hostID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return
	}
	summary, err := handler.service.Summary(r.Context(), hostID)
	respond(w, summary, err)
}

func (handler *HTTPHandler) StartSetup(w http.ResponseWriter, r *http.Request) {
	hostID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return
	}
	session, err := handler.service.StartCardSetup(r.Context(), hostID)
	respond(w, session, err)
}

func (handler *HTTPHandler) FinishSetup(w http.ResponseWriter, r *http.Request) {
	hostID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return
	}
	var request struct {
		SetupIntentID string `json:"setup_intent_id"`
	}
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxRequestBytes))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&request); err != nil || decoder.Decode(&struct{}{}) != io.EOF || request.SetupIntentID == "" {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "setup_intent_id is required"})
		return
	}
	summary, err := handler.service.FinishCardSetup(r.Context(), hostID, request.SetupIntentID)
	respond(w, summary, err)
}

func respond(w http.ResponseWriter, body any, err error) {
	if err == nil {
		writeJSON(w, http.StatusOK, body)
		return
	}
	switch {
	case errors.Is(err, ErrSetupNotComplete):
		writeJSON(w, http.StatusUnprocessableEntity, map[string]string{"error": err.Error()})
	case errors.Is(err, ErrSetupMismatch):
		writeJSON(w, http.StatusForbidden, map[string]string{"error": err.Error()})
	default:
		slog.Error("Host billing request failed", "error", err)
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "could not process your card, try again"})
	}
}

func writeJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}
