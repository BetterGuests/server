package pricing

import (
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

const maxRequestBytes = 8 << 10

type HTTPHandler struct{ manager Manager }

func NewHTTPHandler(manager Manager) *HTTPHandler { return &HTTPHandler{manager: manager} }

func (handler *HTTPHandler) Quote(w http.ResponseWriter, r *http.Request) {
	listingID, err := uuid.Parse(r.PathValue("listing_id"))
	if err != nil {
		writeError(w, ErrListingNotFound)
		return
	}
	stay, err := parseDates(r.URL.Query().Get("starts_on"), r.URL.Query().Get("ends_on"))
	if err != nil {
		writeError(w, err)
		return
	}
	if guestID, signedIn := accounts.UserID(r.Context()); signedIn {
		quote, err := handler.manager.QuoteForGuest(r.Context(), guestID, listingID, stay)
		respond(w, quote, err)
		return
	}
	quote, err := handler.manager.Quote(r.Context(), listingID, stay)
	respond(w, quote, err)
}

func (handler *HTTPHandler) Rates(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	dates, err := parseDates(r.URL.Query().Get("from"), r.URL.Query().Get("to"))
	if err != nil {
		writeError(w, err)
		return
	}
	rates, err := handler.manager.Rates(r.Context(), hostID, listingID, dates)
	respond(w, rates, err)
}

func (handler *HTTPHandler) SetRates(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	var request struct {
		From          string `json:"from"`
		To            string `json:"to"`
		PriceCents    *int   `json:"price_cents"`
		MinimumNights *int   `json:"minimum_nights"`
	}
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxRequestBytes))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&request); err != nil || decoder.Decode(&struct{}{}) != io.EOF {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON request"})
		return
	}
	dates, err := parseDates(request.From, request.To)
	if err != nil {
		writeError(w, err)
		return
	}
	rates, err := handler.manager.SetRates(r.Context(), hostID, listingID, Change{
		Dates: dates, PriceCents: request.PriceCents, MinimumNights: request.MinimumNights,
	})
	respond(w, rates, err)
}

func parseDates(from, to string) (Dates, error) {
	start, startErr := time.Parse(time.DateOnly, from)
	end, endErr := time.Parse(time.DateOnly, to)
	if startErr != nil || endErr != nil {
		return Dates{}, ErrInvalidDates
	}
	return Dates{From: start, To: end}, nil
}

func hostAndListing(w http.ResponseWriter, r *http.Request) (uuid.UUID, uuid.UUID, bool) {
	hostID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return uuid.Nil, uuid.Nil, false
	}
	listingID, err := uuid.Parse(r.PathValue("listing_id"))
	if err != nil {
		writeError(w, ErrListingNotFound)
		return uuid.Nil, uuid.Nil, false
	}
	return hostID, listingID, true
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
	switch {
	case errors.Is(err, ErrListingNotFound):
		status = http.StatusNotFound
	case errors.Is(err, ErrNotListingOwner):
		status = http.StatusForbidden
	case errors.Is(err, ErrUnpriced):
		status = http.StatusConflict
	case errors.Is(err, ErrInvalidDates), errors.Is(err, ErrPastDates), errors.Is(err, ErrRangeTooLong),
		errors.Is(err, ErrInvalidPrice), errors.Is(err, ErrInvalidMinimum):
		status = http.StatusBadRequest
	}
	message := err.Error()
	if status == http.StatusInternalServerError {
		slog.Error("Pricing request failed", "error", err)
		message = "could not load prices"
	}
	writeJSON(w, status, map[string]string{"error": message})
}

func writeJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}
