package agentoauth

import (
	"encoding/json"
	"errors"
	"log/slog"
	"net/http"
	"net/url"
	"strings"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
)

const Scope = "stays"

type HTTPHandler struct {
	service *Service
	api     string // public API origin, e.g. https://api.betterguests.com
	web     string // public web origin, e.g. https://betterguests.com
}

func NewHTTPHandler(service *Service, apiURL, webURL string) *HTTPHandler {
	return &HTTPHandler{service: service, api: strings.TrimRight(apiURL, "/"), web: strings.TrimRight(webURL, "/")}
}

// ResourceMetadataURL is where agents discover how to sign in.
func (h *HTTPHandler) ResourceMetadataURL() string {
	return h.api + "/.well-known/oauth-protected-resource"
}

func (h *HTTPHandler) ProtectedResource(w http.ResponseWriter, r *http.Request) {
	writeJSON(w, http.StatusOK, map[string]any{
		"resource":                 h.api + "/mcp",
		"authorization_servers":    []string{h.api},
		"scopes_supported":         []string{Scope},
		"bearer_methods_supported": []string{"header"},
		"resource_name":            "BetterGuests",
	})
}

func (h *HTTPHandler) ServerMetadata(w http.ResponseWriter, r *http.Request) {
	writeJSON(w, http.StatusOK, map[string]any{
		"issuer":                                h.api,
		"authorization_endpoint":                h.api + "/oauth/authorize",
		"token_endpoint":                        h.api + "/oauth/token",
		"registration_endpoint":                 h.api + "/oauth/register",
		"response_types_supported":              []string{"code"},
		"grant_types_supported":                 []string{"authorization_code", "refresh_token"},
		"code_challenge_methods_supported":      []string{"S256"},
		"token_endpoint_auth_methods_supported": []string{"none"},
		"scopes_supported":                      []string{Scope},
	})
}

func (h *HTTPHandler) Register(w http.ResponseWriter, r *http.Request) {
	var body struct {
		ClientName   string   `json:"client_name"`
		RedirectURIs []string `json:"redirect_uris"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<16)).Decode(&body); err != nil {
		oauthError(w, http.StatusBadRequest, "invalid_client_metadata", "invalid JSON")
		return
	}
	client, err := h.service.RegisterClient(r.Context(), body.ClientName, body.RedirectURIs)
	if errors.Is(err, ErrInvalidRequest) {
		oauthError(w, http.StatusBadRequest, "invalid_redirect_uri", "client_name and https redirect_uris are required")
		return
	}
	if err != nil {
		slog.Error("register oauth client", "error", err)
		oauthError(w, http.StatusInternalServerError, "server_error", "could not register")
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{
		"client_id":                  client.ID,
		"client_name":                client.Name,
		"redirect_uris":              client.RedirectURIs,
		"grant_types":                []string{"authorization_code", "refresh_token"},
		"response_types":             []string{"code"},
		"token_endpoint_auth_method": "none",
	})
}

func authorizeRequest(values url.Values) AuthorizeRequest {
	return AuthorizeRequest{
		ClientID: values.Get("client_id"), RedirectURI: values.Get("redirect_uri"),
		CodeChallenge: values.Get("code_challenge"), CodeChallengeMethod: values.Get("code_challenge_method"),
		ResponseType: values.Get("response_type"),
	}
}

// Authorize validates the request, then sends the guest to the web consent page.
// A bad client or redirect URI is never redirected to; the guest sees an error.
func (h *HTTPHandler) Authorize(w http.ResponseWriter, r *http.Request) {
	if _, err := h.service.Validate(r.Context(), authorizeRequest(r.URL.Query())); err != nil {
		http.Error(w, "This sign-in link is not valid. Go back to the app and try connecting again.", http.StatusBadRequest)
		return
	}
	http.Redirect(w, r, h.web+"/oauth/consent?"+r.URL.RawQuery, http.StatusFound)
}

// Describe tells the consent page which app is asking.
func (h *HTTPHandler) Describe(w http.ResponseWriter, r *http.Request) {
	client, err := h.service.Validate(r.Context(), authorizeRequest(r.URL.Query()))
	if err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid authorization request"})
		return
	}
	host := ""
	if u, err := url.Parse(r.URL.Query().Get("redirect_uri")); err == nil {
		host = u.Host
	}
	writeJSON(w, http.StatusOK, map[string]string{"client_name": client.Name, "redirect_host": host})
}

// Consent is the signed-in guest's answer from the web consent page.
func (h *HTTPHandler) Consent(w http.ResponseWriter, r *http.Request) {
	accountID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return
	}
	var raw struct {
		ClientID            string `json:"client_id"`
		RedirectURI         string `json:"redirect_uri"`
		CodeChallenge       string `json:"code_challenge"`
		CodeChallengeMethod string `json:"code_challenge_method"`
		ResponseType        string `json:"response_type"`
		State               string `json:"state"`
		Approve             bool   `json:"approve"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<16)).Decode(&raw); err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON"})
		return
	}
	req := AuthorizeRequest{ClientID: raw.ClientID, RedirectURI: raw.RedirectURI, CodeChallenge: raw.CodeChallenge,
		CodeChallengeMethod: raw.CodeChallengeMethod, ResponseType: raw.ResponseType}
	if _, err := h.service.Validate(r.Context(), req); err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid authorization request"})
		return
	}
	target, err := url.Parse(req.RedirectURI)
	if err != nil {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid redirect_uri"})
		return
	}
	query := target.Query()
	if raw.State != "" {
		query.Set("state", raw.State)
	}
	if !raw.Approve {
		query.Set("error", "access_denied")
	} else {
		code, err := h.service.Approve(r.Context(), accountID, req)
		if err != nil {
			slog.Error("approve oauth request", "error", err)
			writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "could not approve"})
			return
		}
		query.Set("code", code)
	}
	target.RawQuery = query.Encode()
	writeJSON(w, http.StatusOK, map[string]string{"redirect_url": target.String()})
}

func (h *HTTPHandler) Token(w http.ResponseWriter, r *http.Request) {
	r.Body = http.MaxBytesReader(w, r.Body, 1<<16)
	if err := r.ParseForm(); err != nil {
		oauthError(w, http.StatusBadRequest, "invalid_request", "invalid form")
		return
	}
	var tokens Tokens
	var err error
	switch r.PostForm.Get("grant_type") {
	case "authorization_code":
		tokens, err = h.service.ExchangeCode(r.Context(), r.PostForm.Get("client_id"), r.PostForm.Get("code"),
			r.PostForm.Get("redirect_uri"), r.PostForm.Get("code_verifier"))
	case "refresh_token":
		tokens, err = h.service.Refresh(r.Context(), r.PostForm.Get("client_id"), r.PostForm.Get("refresh_token"))
	default:
		oauthError(w, http.StatusBadRequest, "unsupported_grant_type", "use authorization_code or refresh_token")
		return
	}
	if errors.Is(err, ErrInvalidGrant) {
		oauthError(w, http.StatusBadRequest, "invalid_grant", "the code or token is invalid or expired")
		return
	}
	if err != nil {
		slog.Error("issue oauth token", "error", err)
		oauthError(w, http.StatusInternalServerError, "server_error", "could not issue token")
		return
	}
	w.Header().Set("Cache-Control", "no-store")
	writeJSON(w, http.StatusOK, map[string]any{
		"access_token": tokens.AccessToken, "token_type": "Bearer", "expires_in": tokens.ExpiresIn,
		"refresh_token": tokens.RefreshToken, "scope": Scope,
	})
}

func oauthError(w http.ResponseWriter, status int, code, description string) {
	writeJSON(w, status, map[string]string{"error": code, "error_description": description})
}

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(v)
}

type connectionJSON struct {
	ClientID   string     `json:"client_id"`
	Name       string     `json:"name"`
	LastUsedAt *time.Time `json:"last_used_at"`
	ExpiresAt  time.Time  `json:"expires_at"`
}

// Connections lists the signed-in guest's connected apps.
func (h *HTTPHandler) Connections(w http.ResponseWriter, r *http.Request) {
	accountID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return
	}
	connections, err := h.service.Connections(r.Context(), accountID)
	if err != nil {
		slog.Error("list oauth connections", "error", err)
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "could not load connected apps"})
		return
	}
	out := make([]connectionJSON, 0, len(connections))
	for _, c := range connections {
		out = append(out, connectionJSON{ClientID: c.ClientID, Name: c.Name, LastUsedAt: c.LastUsedAt, ExpiresAt: c.ExpiresAt})
	}
	writeJSON(w, http.StatusOK, map[string]any{"connections": out})
}

// Disconnect ends one app's access for the signed-in guest.
func (h *HTTPHandler) Disconnect(w http.ResponseWriter, r *http.Request) {
	accountID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return
	}
	if err := h.service.Disconnect(r.Context(), accountID, r.PathValue("client_id")); err != nil {
		slog.Error("disconnect oauth client", "error", err)
		writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "could not disconnect"})
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
