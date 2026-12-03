package boosts

import (
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

const maxRequestBytes = 4 << 10

type HTTPHandler struct{ service *Service }

func NewHTTPHandler(service *Service) *HTTPHandler { return &HTTPHandler{service: service} }

func (handler *HTTPHandler) Overview(w http.ResponseWriter, r *http.Request) {
	hostID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return
	}
	overview, err := handler.service.Overview(r.Context(), hostID)
	respond(w, overview, err)
}

func (handler *HTTPHandler) Purchase(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	var request struct {
		Tier      string `json:"tier"`
		AutoRenew bool   `json:"auto_renew"`
	}
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxRequestBytes))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&request); err != nil || decoder.Decode(&struct{}{}) != io.EOF {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "tier is required"})
		return
	}
	boost, err := handler.service.Purchase(r.Context(), hostID, listingID, request.Tier, request.AutoRenew)
	respond(w, boost, err)
}

func (handler *HTTPHandler) StopRenewing(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	boost, err := handler.service.StopRenewing(r.Context(), hostID, listingID)
	respond(w, boost, err)
}

func (handler *HTTPHandler) ResumeRenewing(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	boost, err := handler.service.ResumeRenewing(r.Context(), hostID, listingID)
	respond(w, boost, err)
}

func hostAndListing(w http.ResponseWriter, r *http.Request) (uuid.UUID, uuid.UUID, bool) {
	hostID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return uuid.Nil, uuid.Nil, false
	}
	listingID, err := uuid.Parse(r.PathValue("listing_id"))
	if err != nil {
		writeJSON(w, http.StatusNotFound, map[string]string{"error": ErrListingMissing.Error()})
		return uuid.Nil, uuid.Nil, false
	}
	return hostID, listingID, true
}

func respond(w http.ResponseWriter, body any, err error) {
	if err == nil {
		writeJSON(w, http.StatusOK, body)
		return
	}
	switch {
	case errors.Is(err, ErrUnknownTier):
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
	case errors.Is(err, ErrListingMissing), errors.Is(err, ErrNoBoost):
		writeJSON(w, http.StatusNotFound, map[string]string{"error": err.Error()})
	case errors.Is(err, ErrNotOwner), errors.Is(err, ErrNotPublished), errors.Is(err, ErrNoCard), errors.Is(err, ErrOnHold):
		writeJSON(w, http.StatusForbidden, map[string]string{"error": err.Error()})
	case errors.Is(err, ErrAlreadyBoosted):
		writeJSON(w, http.StatusConflict, map[string]string{"error": err.Error()})
	default:
		slog.Error("Boost request failed", "error", err)
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "could not process the boost, try again"})
	}
}

func writeJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}
