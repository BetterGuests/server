package identityproxy

import (
	"bytes"
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"slices"
	"strings"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/identity"
	"github.com/google/uuid"
)

const secret = "0123456789abcdef0123456789abcdef-proxy-test"

func lookup(values map[string]string) func(string) string {
	return func(key string) string { return values[key] }
}

func TestConfigOnlyAcceptsPrivateOrTLSAddresses(t *testing.T) {
	if _, enabled, err := ConfigFromLookup(lookup(nil)); enabled || err != nil {
		t.Fatalf("unset: enabled %v err %v", enabled, err)
	}
	good := []string{"http://identity-verification.railway.internal:8090", "http://localhost:8090", "https://identity.example.test"}
	for _, raw := range good {
		if _, enabled, err := ConfigFromLookup(lookup(map[string]string{"IDENTITY_SERVICE_URL": raw, "IDENTITY_SERVICE_SECRET": secret})); !enabled || err != nil {
			t.Errorf("%s: enabled %v err %v", raw, enabled, err)
		}
	}
	bad := map[string]map[string]string{
		"public plain http":  {"IDENTITY_SERVICE_URL": "http://identity.example.test", "IDENTITY_SERVICE_SECRET": secret},
		"path":               {"IDENTITY_SERVICE_URL": "https://identity.example.test/api", "IDENTITY_SERVICE_SECRET": secret},
		"user info":          {"IDENTITY_SERVICE_URL": "https://a:b@identity.example.test", "IDENTITY_SERVICE_SECRET": secret},
		"short secret":       {"IDENTITY_SERVICE_URL": "http://localhost:8090", "IDENTITY_SERVICE_SECRET": "short"},
		"secret without url": {"IDENTITY_SERVICE_SECRET": secret},
		"url without secret": {"IDENTITY_SERVICE_URL": "http://localhost:8090"},
		"non-http scheme":    {"IDENTITY_SERVICE_URL": "file:///etc/passwd", "IDENTITY_SERVICE_SECRET": secret},
		"query in the url":   {"IDENTITY_SERVICE_URL": "https://identity.example.test?x=1", "IDENTITY_SERVICE_SECRET": secret},
		"railway lookalike":  {"IDENTITY_SERVICE_URL": "http://railway.internal.example.test", "IDENTITY_SERVICE_SECRET": secret},
	}
	for name, values := range bad {
		if _, _, err := ConfigFromLookup(lookup(values)); err == nil {
			t.Errorf("%s: accepted", name)
		}
	}
}

func handlerFor(t *testing.T, service http.Handler) (*HTTPHandler, func()) {
	t.Helper()
	server := httptest.NewServer(service)
	config, _, err := ConfigFromLookup(lookup(map[string]string{"IDENTITY_SERVICE_URL": strings.Replace(server.URL, "127.0.0.1", "localhost", 1), "IDENTITY_SERVICE_SECRET": secret}))
	if err != nil {
		t.Fatal(err)
	}
	return NewHTTPHandler(NewClient(config)), server.Close
}

func asAccount(request *http.Request, account uuid.UUID) *http.Request {
	return request.WithContext(accounts.WithUserID(request.Context(), account))
}

func TestForwardsSignedRequestsForTheSignedInAccount(t *testing.T) {
	verifier, err := identity.NewVerifier([]byte(secret))
	if err != nil {
		t.Fatal(err)
	}
	account := uuid.New()
	var gotPath, gotQuery string
	var gotAccount uuid.UUID
	handler, closeService := handlerFor(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		signedFor, err := verifier.Verify(r, body)
		if err != nil {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		gotPath, gotQuery, gotAccount = r.URL.Path, r.URL.RawQuery, signedFor
		w.Header().Set("Content-Type", "text/html")
		_, _ = w.Write([]byte(`{"state":"document_received"}`))
	}))
	defer closeService()

	sessionID := uuid.New()
	request := httptest.NewRequest(http.MethodPost, "/api/v1/identity/sessions/"+sessionID.String()+"/upload?side=back&document_type=state_id", bytes.NewReader([]byte{0xFF, 0xD8, 0xFF}))
	request.SetPathValue("session_id", sessionID.String())
	response := httptest.NewRecorder()
	handler.Upload(response, asAccount(request, account))

	if response.Code != http.StatusOK || gotAccount != account {
		t.Fatalf("status %d, signed for %s", response.Code, gotAccount)
	}
	if gotPath != "/internal/v1/sessions/"+sessionID.String()+"/documents/back" || gotQuery != (url.Values{"document_type": {"state_id"}}).Encode() {
		t.Fatalf("forwarded to %s?%s", gotPath, gotQuery)
	}
	if response.Header().Get("Content-Type") != "application/json" || response.Header().Get("Cache-Control") != "no-store" {
		t.Fatalf("headers = %v", response.Header())
	}
}

func TestRefusesBeforeForwarding(t *testing.T) {
	forwarded := 0
	handler, closeService := handlerFor(t, http.HandlerFunc(func(http.ResponseWriter, *http.Request) { forwarded++ }))
	defer closeService()
	account := uuid.New()

	signedOut := httptest.NewRecorder()
	handler.Status(signedOut, httptest.NewRequest(http.MethodGet, "/api/v1/identity/status", nil))

	badID := httptest.NewRequest(http.MethodPost, "/x", nil)
	badID.SetPathValue("session_id", "../reviews")
	badIDResponse := httptest.NewRecorder()
	handler.Submit(badIDResponse, asAccount(badID, account))

	badSide := httptest.NewRequest(http.MethodPost, "/x?side=signature&document_type=passport", nil)
	badSide.SetPathValue("session_id", uuid.NewString())
	badSideResponse := httptest.NewRecorder()
	handler.Upload(badSideResponse, asAccount(badSide, account))

	badJSON := httptest.NewRecorder()
	handler.Start(badJSON, asAccount(httptest.NewRequest(http.MethodPost, "/x", strings.NewReader("{not json")), account))

	if signedOut.Code != http.StatusUnauthorized || badIDResponse.Code != http.StatusNotFound ||
		badSideResponse.Code != http.StatusUnprocessableEntity || badJSON.Code != http.StatusBadRequest || forwarded != 0 {
		t.Fatalf("codes %d %d %d %d, forwarded %d", signedOut.Code, badIDResponse.Code, badSideResponse.Code, badJSON.Code, forwarded)
	}
}

func TestForwardsTheSelfieAndRequirementsToTheService(t *testing.T) {
	var forwarded []string
	handler, closeService := handlerFor(t, http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
		forwarded = append(forwarded, r.Method+" "+r.URL.Path)
	}))
	defer closeService()
	account, sessionID := uuid.New(), uuid.NewString()

	selfie := httptest.NewRequest(http.MethodPost, "/x?side=selfie&document_type=passport", bytes.NewReader([]byte{0xFF, 0xD8, 0xFF}))
	selfie.SetPathValue("session_id", sessionID)
	handler.Upload(httptest.NewRecorder(), asAccount(selfie, account))
	handler.Requirements(httptest.NewRecorder(), asAccount(httptest.NewRequest(http.MethodGet, "/x", nil), account))
	signedOut := httptest.NewRecorder()
	handler.Requirements(signedOut, httptest.NewRequest(http.MethodGet, "/x", nil))

	want := []string{"PUT /internal/v1/sessions/" + sessionID + "/documents/selfie", "GET /internal/v1/requirements"}
	if !slices.Equal(forwarded, want) || signedOut.Code != http.StatusUnauthorized {
		t.Fatalf("forwarded %v, signed out %d", forwarded, signedOut.Code)
	}
}

func TestFailsClosedWhenTheServiceIsDownOrRedirects(t *testing.T) {
	account := uuid.New()
	handler, closeService := handlerFor(t, http.HandlerFunc(func(http.ResponseWriter, *http.Request) {}))
	closeService()
	down := httptest.NewRecorder()
	handler.Status(down, asAccount(httptest.NewRequest(http.MethodGet, "/api/v1/identity/status", nil), account))
	if down.Code != http.StatusServiceUnavailable || !strings.Contains(down.Body.String(), "nothing was approved") {
		t.Fatalf("down: %d %s", down.Code, down.Body.String())
	}

	elsewhere := 0
	other := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { elsewhere++ }))
	defer other.Close()
	redirecting, closeRedirect := handlerFor(t, http.RedirectHandler(other.URL, http.StatusTemporaryRedirect))
	defer closeRedirect()
	moved := httptest.NewRecorder()
	redirecting.Status(moved, asAccount(httptest.NewRequest(http.MethodGet, "/api/v1/identity/status", nil), account))
	if elsewhere != 0 || moved.Code != http.StatusTemporaryRedirect {
		t.Fatalf("a signed request followed a redirect: elsewhere %d, code %d", elsewhere, moved.Code)
	}
}

func TestReviewRoutesForwardOnlyWellFormedIDs(t *testing.T) {
	var paths []string
	handler, closeService := handlerFor(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		paths = append(paths, r.URL.Path)
		w.Header().Set("Content-Type", "image/jpeg")
		_, _ = w.Write([]byte{0xFF, 0xD8, 0xFF})
	}))
	defer closeService()
	reviewer, sessionID, documentID := uuid.New(), uuid.New(), uuid.New()

	photo := httptest.NewRequest(http.MethodGet, "/x", nil)
	photo.SetPathValue("session_id", sessionID.String())
	photo.SetPathValue("document_id", documentID.String())
	photoResponse := httptest.NewRecorder()
	handler.ReviewPhoto(photoResponse, asAccount(photo, reviewer))
	if photoResponse.Code != http.StatusOK || photoResponse.Header().Get("Content-Type") != "image/jpeg" ||
		photoResponse.Header().Get("Cache-Control") != "no-store" || photoResponse.Header().Get("X-Content-Type-Options") != "nosniff" {
		t.Fatalf("photo: %d %v", photoResponse.Code, photoResponse.Header())
	}

	traversal := httptest.NewRequest(http.MethodGet, "/x", nil)
	traversal.SetPathValue("session_id", sessionID.String())
	traversal.SetPathValue("document_id", "../../sessions")
	traversalResponse := httptest.NewRecorder()
	handler.ReviewPhoto(traversalResponse, asAccount(traversal, reviewer))

	if traversalResponse.Code != http.StatusNotFound || len(paths) != 1 ||
		paths[0] != "/internal/v1/reviews/"+sessionID.String()+"/documents/"+documentID.String() {
		t.Fatalf("traversal %d, forwarded %v", traversalResponse.Code, paths)
	}
}

func TestProbeProvesNetworkSecretAndService(t *testing.T) {
	verifier, err := identity.NewVerifier([]byte(secret))
	if err != nil {
		t.Fatal(err)
	}
	ok, closeOK := handlerFor(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if _, err := verifier.Verify(r, nil); err != nil || r.URL.Path != "/internal/v1/status" {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		w.WriteHeader(http.StatusOK)
	}))
	defer closeOK()
	if err := ok.client.Probe(context.Background()); err != nil {
		t.Fatalf("probe against a healthy service: %v", err)
	}

	wrongSecret, closeWrong := handlerFor(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		other, _ := identity.NewVerifier([]byte("another-secret-that-is-at-least-32-bytes"))
		if _, err := other.Verify(r, nil); err != nil {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		w.WriteHeader(http.StatusOK)
	}))
	defer closeWrong()
	if err := wrongSecret.client.Probe(context.Background()); err == nil || !strings.Contains(err.Error(), "401") {
		t.Fatalf("probe with mismatched secrets: %v", err)
	}

	down, closeDown := handlerFor(t, http.HandlerFunc(func(http.ResponseWriter, *http.Request) {}))
	closeDown()
	if err := down.client.Probe(context.Background()); err == nil || !strings.Contains(err.Error(), "unreachable") {
		t.Fatalf("probe against a stopped service: %v", err)
	}
}
