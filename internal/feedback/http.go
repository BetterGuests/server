package feedback

import (
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"strconv"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

type HTTPHandler struct {
	sender Sender
	desk   Desk
}

func NewHTTPHandler(sender Sender, desk Desk) *HTTPHandler {
	return &HTTPHandler{sender: sender, desk: desk}
}

func (handler *HTTPHandler) Send(w http.ResponseWriter, r *http.Request) {
	senderID, ok := authenticated(w, r)
	if !ok {
		return
	}
	var submission Submission
	if !decode(w, r, &submission) {
		return
	}
	receipt, err := handler.sender.Send(r.Context(), senderID, submission)
	if err != nil {
		fail(w, err)
		return
	}
	writeJSON(w, http.StatusCreated, map[string]Receipt{"feedback": receipt})
}

func (handler *HTTPHandler) List(w http.ResponseWriter, r *http.Request) {
	adminID, ok := authenticated(w, r)
	if !ok {
		return
	}
	status := r.URL.Query().Get("status")
	if status != "" && status != "open" && status != "closed" {
		writeError(w, http.StatusBadRequest, "status must be open or closed")
		return
	}
	items, err := handler.desk.List(r.Context(), adminID, status != "closed")
	if err != nil {
		fail(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string][]Item{"feedback": items})
}

func (handler *HTTPHandler) Screenshot(w http.ResponseWriter, r *http.Request) {
	adminID, feedbackID, ok := adminAndFeedback(w, r)
	if !ok {
		return
	}
	screenshot, err := handler.desk.Screenshot(r.Context(), adminID, feedbackID)
	if err != nil {
		fail(w, err)
		return
	}
	w.Header().Set("Content-Type", screenshot.ContentType)
	w.Header().Set("Content-Length", strconv.Itoa(len(screenshot.Data)))
	w.Header().Set("Cache-Control", "private, no-store")
	_, _ = w.Write(screenshot.Data)
}

func (handler *HTTPHandler) Resolve(w http.ResponseWriter, r *http.Request) {
	adminID, feedbackID, ok := adminAndFeedback(w, r)
	if !ok {
		return
	}
	if err := handler.desk.Resolve(r.Context(), adminID, feedbackID); err != nil {
		fail(w, err)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func adminAndFeedback(w http.ResponseWriter, r *http.Request) (adminID, feedbackID uuid.UUID, ok bool) {
	adminID, ok = authenticated(w, r)
	if !ok {
		return uuid.Nil, uuid.Nil, false
	}
	feedbackID, err := uuid.Parse(r.PathValue("feedback_id"))
	if err != nil {
		writeError(w, http.StatusNotFound, ErrFeedbackNotFound.Error())
		return uuid.Nil, uuid.Nil, false
	}
	return adminID, feedbackID, true
}

func authenticated(w http.ResponseWriter, r *http.Request) (uuid.UUID, bool) {
	accountID, ok := accounts.UserID(r.Context())
	if !ok {
		writeError(w, http.StatusUnauthorized, "authentication required")
	}
	return accountID, ok
}

func decode(w http.ResponseWriter, r *http.Request, into any) bool {
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxRequestBodyBytes))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(into); err != nil {
		var tooLarge *http.MaxBytesError
		if errors.As(err, &tooLarge) {
			writeError(w, http.StatusRequestEntityTooLarge, ErrInvalidScreenshot.Error())
			return false
		}
		writeError(w, http.StatusBadRequest, "invalid JSON request")
		return false
	}
	if err := decoder.Decode(&struct{}{}); err != io.EOF {
		writeError(w, http.StatusBadRequest, "request body must contain one JSON object")
		return false
	}
	return true
}

func fail(w http.ResponseWriter, err error) {
	for _, known := range []struct {
		err    error
		status int
	}{
		{ErrInvalidFeedback, http.StatusBadRequest},
		{ErrInvalidMessage, http.StatusBadRequest},
		{ErrInvalidScreenshot, http.StatusBadRequest},
		{ErrFeedbackNotFound, http.StatusNotFound},
		{ErrNotAdmin, http.StatusNotFound},
	} {
		if errors.Is(err, known.err) {
			writeError(w, known.status, known.err.Error())
			return
		}
	}
	slog.Error("Feedback request", "error", err)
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
