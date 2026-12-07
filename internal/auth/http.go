package auth

import (
	"encoding/json"
	"errors"
	"log/slog"
	"net/http"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

const bannedCode = "account_banned"

type Authenticator struct {
	service *AuthService
	// agentAllowed says which method and path an agent token may use. With none
	// set, agent tokens are refused everywhere.
	agentAllowed func(method, path string) bool
}

func (auth *Authenticator) WithAgentAllowlist(allowed func(method, path string) bool) *Authenticator {
	auth.agentAllowed = allowed
	return auth
}

func (auth *Authenticator) agentRefused(r *http.Request) bool {
	return IsAgentToken(r.Header.Get("Authorization")) &&
		(auth.agentAllowed == nil || !auth.agentAllowed(r.Method, r.URL.Path))
}

func NewAuthenticator(service *AuthService) *Authenticator {
	return &Authenticator{service: service}
}

func (auth *Authenticator) Middleware(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if auth.agentRefused(r) {
			writeError(w, http.StatusForbidden, "this token cannot be used for this request")
			return
		}
		accountID, err := auth.service.Authenticate(r.Context(), r.Header.Get("Authorization"))
		switch {
		case errors.Is(err, ErrUnauthenticated):
			slog.Warn("Authentication rejected",
				"error", err,
				"method", r.Method,
				"path", r.URL.Path,
				"remote_addr", r.RemoteAddr,
			)
			writeError(w, http.StatusUnauthorized, "authentication required")
			return
		case errors.Is(err, ErrBanned):
			writeJSON(w, http.StatusForbidden, map[string]string{"error": ErrBanned.Error(), "code": bannedCode})
			return
		case err != nil:
			slog.Error("Authenticate request", "error", err)
			writeError(w, http.StatusInternalServerError, "could not authenticate request")
			return
		}

		signedIn(w, r, next, accountID)
	})
}

// signedIn serves a request as the account. Its answer belongs to that account
// alone, so shared caches (CDNs, proxies) must never store it; a handler may
// still set its own Cache-Control.
func signedIn(w http.ResponseWriter, r *http.Request, next http.Handler, accountID uuid.UUID) {
	w.Header().Set("Cache-Control", "private, no-store")
	next.ServeHTTP(w, r.WithContext(accounts.WithUserID(r.Context(), accountID)))
}

func (auth *Authenticator) Optional(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") == "" || auth.agentRefused(r) {
			next.ServeHTTP(w, r)
			return
		}
		accountID, err := auth.service.Authenticate(r.Context(), r.Header.Get("Authorization"))
		switch {
		case errors.Is(err, ErrUnauthenticated), errors.Is(err, ErrBanned):
			next.ServeHTTP(w, r)
		case err != nil:
			slog.Error("Authenticate optional request", "error", err)
			writeError(w, http.StatusInternalServerError, "could not authenticate request")
		default:
			signedIn(w, r, next, accountID)
		}
	})
}

func writeError(w http.ResponseWriter, status int, message string) {
	writeJSON(w, status, map[string]string{"error": message})
}

func writeJSON(w http.ResponseWriter, status int, body map[string]string) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}
