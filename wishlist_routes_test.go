package main

import (
	"context"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/wishlists"
	"github.com/google/uuid"
)

type shelfStub struct{ calls []string }

func (stub *shelfStub) record(call string) { stub.calls = append(stub.calls, call) }

func (stub *shelfStub) List(context.Context, uuid.UUID) ([]wishlists.Wishlist, error) {
	stub.record("list")
	return []wishlists.Wishlist{}, nil
}

func (stub *shelfStub) Save(context.Context, uuid.UUID, uuid.UUID, wishlists.Draft) (wishlists.Wishlist, bool, error) {
	stub.record("save")
	return wishlists.Wishlist{}, false, nil
}

func (stub *shelfStub) Rename(context.Context, uuid.UUID, uuid.UUID, string) (wishlists.Wishlist, error) {
	stub.record("rename")
	return wishlists.Wishlist{}, nil
}

func (stub *shelfStub) Delete(context.Context, uuid.UUID, uuid.UUID) error {
	stub.record("delete")
	return nil
}

func (stub *shelfStub) AddStay(context.Context, uuid.UUID, uuid.UUID, wishlists.SavedStay) (wishlists.Wishlist, error) {
	stub.record("add")
	return wishlists.Wishlist{}, nil
}

func (stub *shelfStub) RemoveStay(context.Context, uuid.UUID, uuid.UUID, uuid.UUID) error {
	stub.record("remove")
	return nil
}

func (stub *shelfStub) RemoveEverywhere(context.Context, uuid.UUID, uuid.UUID) error {
	stub.record("everywhere")
	return nil
}

func (stub *shelfStub) Import(context.Context, uuid.UUID, []wishlists.Upload) ([]wishlists.Wishlist, error) {
	stub.record("import")
	return []wishlists.Wishlist{}, nil
}

func TestWishlistRoutesNeedASignInAndLimitImports(t *testing.T) {
	stub := &shelfStub{}
	account := uuid.New()
	handler := routes(routeDeps{
		wishlists: wishlists.NewHTTPHandler(stub),
		authenticate: func(next http.Handler) http.Handler {
			return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Header.Get("Authorization") == "" {
					w.WriteHeader(http.StatusUnauthorized)
					return
				}
				next.ServeHTTP(w, r.WithContext(accounts.WithUserID(r.Context(), account)))
			})
		},
	})
	send := func(method, path, body string, signedIn bool) int {
		request := httptest.NewRequest(method, path, strings.NewReader(body))
		request.Header.Set("X-Forwarded-Proto", "https")
		if signedIn {
			request.Header.Set("Authorization", "Bearer test")
		}
		response := httptest.NewRecorder()
		handler.ServeHTTP(response, request)
		return response.Code
	}
	list := "/api/v1/wishlists/" + uuid.NewString()
	stay := "/listings/" + uuid.NewString()

	if got := send(http.MethodGet, "/api/v1/wishlists", "", false); got != http.StatusUnauthorized {
		t.Fatalf("signed out = %d", got)
	}
	for _, request := range []struct {
		method, path, body string
	}{
		{http.MethodGet, "/api/v1/wishlists", ""},
		{http.MethodPut, list, `{"name":"Lake"}`},
		{http.MethodPatch, list, `{"name":"Lake"}`},
		{http.MethodDelete, list, ""},
		{http.MethodPut, list + stay, ""},
		{http.MethodDelete, list + stay, ""},
		{http.MethodDelete, "/api/v1/wishlists" + stay, ""},
	} {
		if got := send(request.method, request.path, request.body, true); got >= http.StatusMultipleChoices {
			t.Fatalf("%s %s = %d", request.method, request.path, got)
		}
	}
	want := []string{"list", "save", "rename", "delete", "add", "remove", "everywhere"}
	if !slices.Equal(stub.calls, want) {
		t.Fatalf("calls = %v", stub.calls)
	}
	for attempt := 1; attempt <= wishlistImportBudget.RequestsPerWindow; attempt++ {
		if got := send(http.MethodPost, "/api/v1/wishlists/import", `{"wishlists":[]}`, true); got != http.StatusOK {
			t.Fatalf("import %d = %d", attempt, got)
		}
	}
	if got := send(http.MethodPost, "/api/v1/wishlists/import", `{"wishlists":[]}`, true); got != http.StatusTooManyRequests {
		t.Fatalf("over the limit = %d", got)
	}
}
