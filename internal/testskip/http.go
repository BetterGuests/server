package testskip

import (
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

type HTTPHandler struct {
	skipper Skipper
}

func NewHTTPHandler(skipper Skipper) *HTTPHandler {
	return &HTTPHandler{skipper: skipper}
}

func (handler *HTTPHandler) Stages(w http.ResponseWriter, r *http.Request) {
	memberID, bookingID, ok := memberAndBooking(w, r)
	if !ok {
		return
	}
	stages, err := handler.skipper.Stages(r.Context(), memberID, bookingID)
	if err != nil {
		fail(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string][]Stage{"stages": stages})
}

func (handler *HTTPHandler) Skip(w http.ResponseWriter, r *http.Request) {
	memberID, bookingID, ok := memberAndBooking(w, r)
	if !ok {
		return
	}
	var request struct {
		Stage Stage `json:"stage"`
	}
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxRequestBodyBytes))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&request); err != nil || decoder.Decode(&struct{}{}) != io.EOF {
		writeError(w, http.StatusBadRequest, "invalid JSON request")
		return
	}
	if err := handler.skipper.Skip(r.Context(), memberID, bookingID, request.Stage); err != nil {
		fail(w, err)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func memberAndBooking(w http.ResponseWriter, r *http.Request) (memberID, bookingID uuid.UUID, ok bool) {
	memberID, ok = accounts.UserID(r.Context())
	if !ok {
		writeError(w, http.StatusUnauthorized, "authentication required")
		return uuid.Nil, uuid.Nil, false
	}
	bookingID, err := uuid.Parse(r.PathValue("booking_id"))
	if err != nil {
		writeError(w, http.StatusNotFound, ErrNotTestBooking.Error())
		return uuid.Nil, uuid.Nil, false
	}
	return memberID, bookingID, true
}

func fail(w http.ResponseWriter, err error) {
	for _, known := range []struct {
		err    error
		status int
	}{
		{ErrNotTestBooking, http.StatusNotFound},
		{ErrStageUnavailable, http.StatusConflict},
		{ErrDatesTaken, http.StatusConflict},
	} {
		if errors.Is(err, known.err) {
			writeError(w, known.status, known.err.Error())
			return
		}
	}
	slog.Error("Time skip request", "error", err)
	writeError(w, http.StatusInternalServerError, "something went wrong")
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
