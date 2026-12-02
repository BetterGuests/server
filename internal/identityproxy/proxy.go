// Package identityproxy is the main API's side of the native ID check. It
// authenticates the person (Clerk, through the existing middleware), checks
// path values, signs each request with IDENTITY_SERVICE_SECRET and forwards
// it to the private identity-verification service. It holds no ID data and
// makes no decisions; if the service can't be reached, nothing is approved.
package identityproxy

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/url"
	"strings"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/identity"
	"github.com/google/uuid"
)

const (
	// Under the main API's 30-second WriteTimeout (server.go); the service caps
	// document checks at 20 seconds.
	requestTimeout  = 28 * time.Second
	maxResponseSize = identity.MaxUploadBytes + 1<<20
	maxJSONBody     = 16 << 10
)

var (
	ErrNotConfigured = errors.New("IDENTITY_SERVICE_URL and IDENTITY_SERVICE_SECRET must be set together")
	errBadServiceURL = errors.New("IDENTITY_SERVICE_URL must be an http://….railway.internal, http://localhost or https:// address with no path")
)

type Config struct {
	BaseURL *url.URL
	Secret  []byte
}

// ConfigFromLookup returns ok=false when the native check isn't set up, so
// its routes stay unmounted.
func ConfigFromLookup(lookup func(string) string) (Config, bool, error) {
	raw, secret := strings.TrimSpace(lookup("IDENTITY_SERVICE_URL")), lookup("IDENTITY_SERVICE_SECRET")
	if raw == "" && secret == "" {
		return Config{}, false, nil
	}
	if raw == "" || secret == "" {
		return Config{}, false, ErrNotConfigured
	}
	if len(secret) < 32 {
		return Config{}, false, identity.ErrWeakServiceSecret
	}
	parsed, err := url.Parse(raw)
	if err != nil || parsed.Host == "" || (parsed.Path != "" && parsed.Path != "/") || parsed.RawQuery != "" || parsed.User != nil {
		return Config{}, false, errBadServiceURL
	}
	host := parsed.Hostname()
	private := strings.HasSuffix(host, ".railway.internal") || host == "localhost" || host == "127.0.0.1"
	if !(parsed.Scheme == "https" || (parsed.Scheme == "http" && private)) {
		return Config{}, false, errBadServiceURL
	}
	parsed.Path = ""
	return Config{BaseURL: parsed, Secret: []byte(secret)}, true, nil
}

type Client struct {
	config Config
	http   *http.Client
	now    func() time.Time
}

func NewClient(config Config) *Client {
	return &Client{
		config: config,
		// No redirects: a redirect could send a signed request elsewhere.
		http: &http.Client{Timeout: requestTimeout, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }},
		now:  time.Now,
	}
}

// forward signs and sends one request, then copies the service's status,
// content type and body back to the browser.
func (client *Client) forward(w http.ResponseWriter, r *http.Request, account uuid.UUID, method, path string, query url.Values, body []byte) {
	target := *client.config.BaseURL
	target.Path = path
	target.RawQuery = query.Encode()
	ctx, cancel := context.WithTimeout(r.Context(), requestTimeout)
	defer cancel()
	request, err := http.NewRequestWithContext(ctx, method, target.String(), bytes.NewReader(body))
	if err != nil {
		unavailable(w, err)
		return
	}
	if err := identity.Sign(request, client.config.Secret, account, body, client.now()); err != nil {
		unavailable(w, err)
		return
	}
	if len(body) > 0 {
		request.Header.Set("Content-Type", "application/octet-stream")
	}
	response, err := client.http.Do(request)
	if err != nil {
		unavailable(w, err)
		return
	}
	defer response.Body.Close()
	payload, err := io.ReadAll(io.LimitReader(response.Body, maxResponseSize))
	if err != nil {
		unavailable(w, err)
		return
	}
	contentType := response.Header.Get("Content-Type")
	if contentType != "application/json" && contentType != "image/jpeg" {
		contentType = "application/json"
	}
	w.Header().Set("Content-Type", contentType)
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("X-Content-Type-Options", "nosniff")
	if contentType == "image/jpeg" {
		w.Header().Set("Content-Disposition", "inline")
	}
	w.WriteHeader(response.StatusCode)
	_, _ = w.Write(payload)
}

func unavailable(w http.ResponseWriter, err error) {
	slog.Error("ID check service unreachable", "error_kind", fmt.Sprintf("%T", err))
	writeError(w, http.StatusServiceUnavailable, "the ID check isn't available right now; nothing was approved")
}

func writeError(w http.ResponseWriter, status int, message string) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]string{"error": message})
}

// HTTPHandler exposes /api/v1/identity/* on the main API.
type NameSource interface {
	LegalName(ctx context.Context, accountID uuid.UUID) (first, last string, err error)
}

type HTTPHandler struct {
	client *Client
	names  NameSource
}

func NewHTTPHandler(client *Client) *HTTPHandler { return &HTTPHandler{client: client} }

func (handler *HTTPHandler) WithNames(names NameSource) *HTTPHandler {
	handler.names = names
	return handler
}

const maxNameBytes = 100

func signedIn(w http.ResponseWriter, r *http.Request) (uuid.UUID, bool) {
	account, ok := accounts.UserID(r.Context())
	if !ok {
		writeError(w, http.StatusUnauthorized, "sign in to verify your ID")
		return uuid.Nil, false
	}
	return account, true
}

func sessionPath(w http.ResponseWriter, r *http.Request, suffix string) (string, bool) {
	id, err := uuid.Parse(r.PathValue("session_id"))
	if err != nil {
		writeError(w, http.StatusNotFound, identity.ErrNotFound.Error())
		return "", false
	}
	return "/internal/v1/sessions/" + id.String() + suffix, true
}

func readJSON(w http.ResponseWriter, r *http.Request) ([]byte, bool) {
	body, err := io.ReadAll(http.MaxBytesReader(w, r.Body, maxJSONBody))
	if err != nil {
		writeError(w, http.StatusRequestEntityTooLarge, "request too large")
		return nil, false
	}
	if !json.Valid(body) {
		writeError(w, http.StatusBadRequest, "invalid JSON request")
		return nil, false
	}
	return body, true
}

func (handler *HTTPHandler) Start(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	body, ok := readJSON(w, r)
	if !ok {
		return
	}
	handler.client.forward(w, r, account, http.MethodPost, "/internal/v1/sessions", nil, body)
}

func (handler *HTTPHandler) Claim(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	body, ok := readJSON(w, r)
	if !ok {
		return
	}
	handler.client.forward(w, r, account, http.MethodPost, "/internal/v1/sessions/claim", nil, body)
}

func (handler *HTTPHandler) SessionStatus(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	path, ok := sessionPath(w, r, "")
	if !ok {
		return
	}
	handler.client.forward(w, r, account, http.MethodGet, path, nil, nil)
}

func (handler *HTTPHandler) Status(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	handler.client.forward(w, r, account, http.MethodGet, "/internal/v1/status", nil, nil)
}

var (
	sides = map[string]bool{"front": true, "back": true, "passport": true, "selfie": true}
	kinds = map[string]bool{"drivers_license": true, "state_id": true, "passport": true}
)

func (handler *HTTPHandler) Requirements(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	var query url.Values
	if state := r.URL.Query().Get("state"); len(state) == 2 {
		query = url.Values{"state": {state}}
	}
	handler.client.forward(w, r, account, http.MethodGet, "/internal/v1/requirements", query, nil)
}

// Upload takes one photo as the raw request body (image/jpeg or image/png).
func (handler *HTTPHandler) Upload(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	side, kind := r.URL.Query().Get("side"), r.URL.Query().Get("document_type")
	if !sides[side] || !kinds[kind] {
		writeError(w, http.StatusUnprocessableEntity, "choose a document type and side")
		return
	}
	path, ok := sessionPath(w, r, "/documents/"+side)
	if !ok {
		return
	}
	body, err := io.ReadAll(http.MaxBytesReader(w, r.Body, identity.MaxUploadBytes))
	if err != nil {
		writeError(w, http.StatusRequestEntityTooLarge, identity.ErrUploadTooLarge.Error())
		return
	}
	query := url.Values{"document_type": {kind}}
	if !copyIssuer(w, r, query) {
		return
	}
	handler.client.forward(w, r, account, http.MethodPut, path, query, body)
}

// Submit forwards the issuing state of a license or state ID, so states
// that restrict barcode scanning are never scanned (identity/barcode_law.go).
func (handler *HTTPHandler) Submit(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	path, ok := sessionPath(w, r, "/submit")
	if !ok {
		return
	}
	query := url.Values{}
	if !copyIssuer(w, r, query) {
		return
	}
	if handler.names != nil {
		first, last, err := handler.names.LegalName(r.Context(), account)
		if err != nil {
			unavailable(w, err)
			return
		}
		if first == "" || last == "" || len(first) > maxNameBytes || len(last) > maxNameBytes {
			writeError(w, http.StatusUnprocessableEntity, "add your first and last name to your account, then check your ID")
			return
		}
		query.Set("account_first", first)
		query.Set("account_last", last)
	}
	handler.client.forward(w, r, account, http.MethodPost, path, query, nil)
}

// copyIssuer passes the issuing state and the guest's barcode choice to the
// identity service, refusing anything that isn't two capital letters.
func copyIssuer(w http.ResponseWriter, r *http.Request, query url.Values) bool {
	if issuer := r.URL.Query().Get("issuing_region"); issuer != "" {
		if len(issuer) != 2 || strings.Trim(issuer, "ABCDEFGHIJKLMNOPQRSTUVWXYZ") != "" {
			writeError(w, http.StatusUnprocessableEntity, identity.ErrIssuerRequired.Error())
			return false
		}
		query.Set("issuing_region", issuer)
	}
	if r.URL.Query().Get("barcode") == "skip" {
		query.Set("barcode", "skip")
	}
	return true
}

func (handler *HTTPHandler) Cancel(w http.ResponseWriter, r *http.Request) {
	handler.sessionAction(w, r, "/cancel")
}

func (handler *HTTPHandler) sessionAction(w http.ResponseWriter, r *http.Request, suffix string) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	path, ok := sessionPath(w, r, suffix)
	if !ok {
		return
	}
	handler.client.forward(w, r, account, http.MethodPost, path, nil, nil)
}

// Admin review. The service checks app.is_admin() in the database, refuses
// a reviewer's own check, and audits every opened review and viewed photo.

func reviewPath(w http.ResponseWriter, r *http.Request, suffix string) (string, bool) {
	id, err := uuid.Parse(r.PathValue("session_id"))
	if err != nil {
		writeError(w, http.StatusNotFound, identity.ErrNotFound.Error())
		return "", false
	}
	return "/internal/v1/reviews/" + id.String() + suffix, true
}

func (handler *HTTPHandler) ReviewQueue(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	handler.client.forward(w, r, account, http.MethodGet, "/internal/v1/reviews", nil, nil)
}

func (handler *HTTPHandler) ReviewItem(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	path, ok := reviewPath(w, r, "")
	if !ok {
		return
	}
	handler.client.forward(w, r, account, http.MethodGet, path, nil, nil)
}

func (handler *HTTPHandler) ReviewPhoto(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	documentID, err := uuid.Parse(r.PathValue("document_id"))
	if err != nil {
		writeError(w, http.StatusNotFound, identity.ErrNotFound.Error())
		return
	}
	path, ok := reviewPath(w, r, "/documents/"+documentID.String())
	if !ok {
		return
	}
	handler.client.forward(w, r, account, http.MethodGet, path, nil, nil)
}

// LegalHold places or releases a hold on a session's photos (admin only,
// checked and audited by the service).
func (handler *HTTPHandler) LegalHold(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	path, ok := reviewPath(w, r, "/hold")
	if !ok {
		return
	}
	body, ok := readJSON(w, r)
	if !ok {
		return
	}
	handler.client.forward(w, r, account, http.MethodPost, path, nil, body)
}

func (handler *HTTPHandler) Decide(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	path, ok := reviewPath(w, r, "/decision")
	if !ok {
		return
	}
	body, ok := readJSON(w, r)
	if !ok {
		return
	}
	handler.client.forward(w, r, account, http.MethodPost, path, nil, body)
}
