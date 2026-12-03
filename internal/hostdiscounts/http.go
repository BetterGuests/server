package hostdiscounts

import (
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
)

const maxRequestBytes = 8 << 10

type HTTPHandler struct{ manager Manager }

func NewHTTPHandler(manager Manager) *HTTPHandler { return &HTTPHandler{manager: manager} }

func (handler *HTTPHandler) Get(w http.ResponseWriter, r *http.Request) {
	hostID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return
	}
	settings, err := handler.manager.Tiers(r.Context(), hostID)
	respond(w, settings, err)
}

func (handler *HTTPHandler) GuestListingDiscounts(w http.ResponseWriter, r *http.Request) {
	guestID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return
	}
	percents, err := handler.manager.ListingPercents(r.Context(), guestID)
	if err != nil {
		writeError(w, err)
		return
	}
	discounts := make(map[string]int, len(percents))
	for listingID, percent := range percents {
		discounts[listingID.String()] = percent
	}
	w.Header().Set("Cache-Control", "private, no-store")
	writeJSON(w, http.StatusOK, map[string]any{"discounts": discounts})
}

func (handler *HTTPHandler) Put(w http.ResponseWriter, r *http.Request) {
	hostID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return
	}
	var request struct {
		Tiers []TierChange `json:"tiers"`
	}
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxRequestBytes))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&request); err != nil || decoder.Decode(&struct{}{}) != io.EOF {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON request"})
		return
	}
	settings, err := handler.manager.SetTiers(r.Context(), hostID, request.Tiers)
	respond(w, settings, err)
}

func respond(w http.ResponseWriter, body any, err error) {
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, body)
}

func writeError(w http.ResponseWriter, err error) {
	status := http.StatusInternalServerError
	message := "could not process discounts, try again"
	switch {
	case errors.Is(err, ErrInvalidTiers), errors.Is(err, ErrInvalidPercent):
		status = http.StatusBadRequest
		message = err.Error()
	default:
		slog.Error("Host discount request failed", "error", err)
	}
	writeJSON(w, status, map[string]string{"error": message})
}

func writeJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}
