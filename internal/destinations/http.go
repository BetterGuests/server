package destinations

import (
	"encoding/json"
	"errors"
	"log/slog"
	"net/http"
	"strings"
)

const maxQueryLength = 120

type HTTPHandler struct {
	resolver  Resolver
	suggester Suggester
}

func NewHTTPHandler(resolver Resolver, suggester Suggester) *HTTPHandler {
	return &HTTPHandler{resolver: resolver, suggester: suggester}
}

func queryText(r *http.Request) (string, bool) {
	text := strings.TrimSpace(r.URL.Query().Get("q"))
	return text, len(text) <= maxQueryLength
}

// Suggest answers GET /api/v1/destinations/suggest?q= with up to six places.
func (handler *HTTPHandler) Suggest(w http.ResponseWriter, r *http.Request) {
	text, ok := queryText(r)
	if !ok {
		writeError(w, http.StatusBadRequest, "search is too long")
		return
	}
	suggestions, err := handler.suggester.Suggest(r.Context(), text)
	if err != nil {
		slog.Error("suggest destinations", "error", err)
		writeError(w, http.StatusInternalServerError, "could not load suggestions")
		return
	}
	writeJSON(w, http.StatusOK, "public, max-age=60", map[string]any{"suggestions": suggestions})
}

// Resolve answers GET /api/v1/destinations/resolve?q= with the place a search means.
func (handler *HTTPHandler) Resolve(w http.ResponseWriter, r *http.Request) {
	text, ok := queryText(r)
	if !ok {
		writeError(w, http.StatusBadRequest, "search is too long")
		return
	}
	destination, err := handler.resolver.Resolve(r.Context(), text)
	if err != nil {
		writeResolveError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, "public, max-age=300", map[string]any{"destination": destination})
}

func writeResolveError(w http.ResponseWriter, err error) {
	switch {
	case errors.Is(err, ErrEmptyQuery):
		writeError(w, http.StatusBadRequest, err.Error())
	case errors.Is(err, ErrUnknownDestination):
		writeError(w, http.StatusNotFound, err.Error())
	case errors.Is(err, ErrGeocoderUnavailable):
		slog.Warn("resolve destination", "error", err)
		writeError(w, http.StatusServiceUnavailable, ErrGeocoderUnavailable.Error())
	default:
		slog.Error("resolve destination", "error", err)
		writeError(w, http.StatusInternalServerError, "could not look up that place")
	}
}

func writeJSON(w http.ResponseWriter, status int, cacheControl string, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", cacheControl)
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}

func writeError(w http.ResponseWriter, status int, message string) {
	writeJSON(w, status, "no-store", map[string]string{"error": message})
}
