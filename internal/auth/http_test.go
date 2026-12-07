package auth

import (
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

func TestMiddlewareStoresAuthenticatedAccount(t *testing.T) {
	provisioner := &provisionerStub{accountID: uuid.New()}
	authenticator := NewAuthenticator(NewAuthService(
		verifierStub{identity: ClerkIdentity{UserID: "clerk-user"}},
		provisioner,
	))
	request := httptest.NewRequest(http.MethodGet, "/", nil)
	request.Header.Set("Authorization", "Bearer token")
	response := httptest.NewRecorder()

	authenticator.Middleware(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		accountID, ok := accounts.UserID(r.Context())
		if !ok || accountID != provisioner.accountID {
			t.Fatalf("unexpected account: %v %v", accountID, ok)
		}
		w.WriteHeader(http.StatusNoContent)
	})).ServeHTTP(response, request)

	if response.Code != http.StatusNoContent {
		t.Fatalf("expected 204, got %d", response.Code)
	}
}

func TestMiddlewareRejectsUnauthenticatedRequests(t *testing.T) {
	request := httptest.NewRequest(http.MethodGet, "/", nil)
	response := httptest.NewRecorder()

	authenticator := NewAuthenticator(NewAuthService(verifierStub{}, &provisionerStub{}))
	authenticator.Middleware(http.HandlerFunc(func(http.ResponseWriter, *http.Request) {
		t.Fatal("unauthenticated request reached handler")
	})).ServeHTTP(response, request)

	if response.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401, got %d", response.Code)
	}
}

func TestMiddlewareReturnsServerErrorWhenProvisioningFails(t *testing.T) {
	authenticator := NewAuthenticator(NewAuthService(
		verifierStub{identity: ClerkIdentity{UserID: "clerk-user"}},
		&provisionerStub{err: errors.New("database unavailable")},
	))
	request := httptest.NewRequest(http.MethodGet, "/", nil)
	request.Header.Set("Authorization", "Bearer token")
	response := httptest.NewRecorder()

	authenticator.Middleware(http.HandlerFunc(func(http.ResponseWriter, *http.Request) {
		t.Fatal("request reached handler despite provisioning failure")
	})).ServeHTTP(response, request)

	if response.Code != http.StatusInternalServerError {
		t.Fatalf("expected 500, got %d", response.Code)
	}
}

func serveOptional(t *testing.T, authenticator *Authenticator, header string) (int, bool) {
	t.Helper()
	request := httptest.NewRequest(http.MethodGet, "/", nil)
	if header != "" {
		request.Header.Set("Authorization", header)
	}
	response := httptest.NewRecorder()
	var signedIn bool
	authenticator.Optional(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, signedIn = accounts.UserID(r.Context())
		w.WriteHeader(http.StatusNoContent)
	})).ServeHTTP(response, request)
	return response.Code, signedIn
}

func TestOptionalAuthenticationLetsAnonymousRequestsThrough(t *testing.T) {
	authenticator := NewAuthenticator(NewAuthService(verifierStub{}, &provisionerStub{}))
	if code, signedIn := serveOptional(t, authenticator, ""); code != http.StatusNoContent || signedIn {
		t.Fatalf("no header: %d %v", code, signedIn)
	}
}

func TestOptionalAuthenticationIgnoresAnInvalidToken(t *testing.T) {
	authenticator := NewAuthenticator(NewAuthService(verifierStub{err: errors.New("expired")}, &provisionerStub{}))
	if code, signedIn := serveOptional(t, authenticator, "Bearer stale"); code != http.StatusNoContent || signedIn {
		t.Fatalf("stale token: %d %v", code, signedIn)
	}
}

func TestOptionalAuthenticationStoresTheAccountForAValidToken(t *testing.T) {
	provisioner := &provisionerStub{accountID: uuid.New()}
	authenticator := NewAuthenticator(NewAuthService(verifierStub{identity: ClerkIdentity{UserID: "clerk-user"}}, provisioner))
	if code, signedIn := serveOptional(t, authenticator, "Bearer token"); code != http.StatusNoContent || !signedIn {
		t.Fatalf("valid token: %d %v", code, signedIn)
	}
}

func TestOptionalAuthenticationStillFailsOnServerErrors(t *testing.T) {
	authenticator := NewAuthenticator(NewAuthService(
		verifierStub{identity: ClerkIdentity{UserID: "clerk-user"}},
		&provisionerStub{err: errors.New("database unavailable")},
	))
	if code, _ := serveOptional(t, authenticator, "Bearer token"); code != http.StatusInternalServerError {
		t.Fatalf("provisioning failure: %d", code)
	}
}

func TestSignedInAnswersAreNeverStoredByASharedCache(t *testing.T) {
	authenticator := NewAuthenticator(NewAuthService(
		verifierStub{identity: ClerkIdentity{UserID: "clerk-user"}},
		&provisionerStub{accountID: uuid.New()},
	))
	ok := http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(http.StatusNoContent) })
	for name, handler := range map[string]http.Handler{
		"required": authenticator.Middleware(ok),
		"optional": authenticator.Optional(ok),
	} {
		request := httptest.NewRequest(http.MethodGet, "/", nil)
		request.Header.Set("Authorization", "Bearer token")
		response := httptest.NewRecorder()
		handler.ServeHTTP(response, request)
		if got := response.Header().Get("Cache-Control"); got != "private, no-store" {
			t.Fatalf("%s: Cache-Control = %q", name, got)
		}
	}

	anonymous := httptest.NewRecorder()
	authenticator.Optional(ok).ServeHTTP(anonymous, httptest.NewRequest(http.MethodGet, "/", nil))
	if got := anonymous.Header().Get("Cache-Control"); got != "" {
		t.Fatalf("anonymous: Cache-Control = %q, the handler decides", got)
	}
}
