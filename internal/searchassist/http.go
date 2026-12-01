package searchassist

import (
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
)

const maxRequestBytes = 4 << 10

type HTTPHandler struct{ interpreter Interpreter }

func NewHTTPHandler(interpreter Interpreter) *HTTPHandler {
	return &HTTPHandler{interpreter: interpreter}
}

func (handler *HTTPHandler) Interpret(w http.ResponseWriter, r *http.Request) {
	var request struct {
		Query string `json:"query"`
		Today string `json:"today"`
	}
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxRequestBytes))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&request); err != nil || decoder.Decode(&struct{}{}) != io.EOF {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON request"})
		return
	}
	interpretation, err := handler.interpreter.Interpret(r.Context(), Query{Text: request.Query, Today: request.Today})
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, interpretation)
}

func writeError(w http.ResponseWriter, err error) {
	switch {
	case errors.Is(err, ErrInvalidQuery):
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "Describe your stay in 300 characters or fewer."})
	case errors.Is(err, ErrNotUnderstood):
		writeJSON(w, http.StatusUnprocessableEntity, map[string]string{"error": "We couldn't read that search. Try a place, dates or guests."})
	default:
		slog.Error("search assistant", "error", err)
		writeJSON(w, http.StatusServiceUnavailable, map[string]string{"error": "Smart search is unavailable right now."})
	}
}

func writeJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	if err := json.NewEncoder(w).Encode(body); err != nil {
		slog.Error("write search response", "error", err)
	}
}
