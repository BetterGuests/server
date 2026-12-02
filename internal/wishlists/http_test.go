package wishlists_test

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/wishlists"
	"github.com/google/uuid"
)

type stubShelf struct {
	wishlists.Shelf
	err     error
	created bool
	owner   uuid.UUID
	stay    wishlists.SavedStay
}

func (shelf *stubShelf) Save(_ context.Context, ownerID, wishlistID uuid.UUID, draft wishlists.Draft) (wishlists.Wishlist, bool, error) {
	shelf.owner = ownerID
	return wishlists.Wishlist{ID: wishlistID, Name: draft.Name, Stays: []wishlists.Stay{}}, shelf.created, shelf.err
}

func (shelf *stubShelf) AddStay(_ context.Context, ownerID, wishlistID uuid.UUID, stay wishlists.SavedStay) (wishlists.Wishlist, error) {
	shelf.owner, shelf.stay = ownerID, stay
	return wishlists.Wishlist{ID: wishlistID, Stays: []wishlists.Stay{}}, shelf.err
}

func (shelf *stubShelf) Delete(_ context.Context, ownerID, _ uuid.UUID) error {
	shelf.owner = ownerID
	return shelf.err
}

func call(handler http.HandlerFunc, owner uuid.UUID, body string, path map[string]string) *httptest.ResponseRecorder {
	request := httptest.NewRequest(http.MethodPut, "/api/v1/wishlists", strings.NewReader(body))
	for key, value := range path {
		request.SetPathValue(key, value)
	}
	if owner != uuid.Nil {
		request = request.WithContext(accounts.WithUserID(request.Context(), owner))
	}
	recorder := httptest.NewRecorder()
	handler(recorder, request)
	return recorder
}

func TestSaveAnswersCreatedOnlyForANewWishlist(t *testing.T) {
	owner := uuid.New()
	for _, test := range []struct {
		created bool
		status  int
	}{{true, http.StatusCreated}, {false, http.StatusOK}} {
		shelf := &stubShelf{created: test.created}
		response := call(wishlists.NewHTTPHandler(shelf).Save, owner, `{"name":"Lake"}`, map[string]string{"wishlist_id": uuid.NewString()})
		if response.Code != test.status || shelf.owner != owner {
			t.Fatalf("status = %d owner = %v", response.Code, shelf.owner)
		}
		if !strings.Contains(response.Body.String(), `"stays":[]`) {
			t.Fatalf("body = %s", response.Body)
		}
	}
}

func TestTheOwnerComesFromTheSignInAndNeverTheBody(t *testing.T) {
	shelf := &stubShelf{}
	response := call(wishlists.NewHTTPHandler(shelf).Save, uuid.New(), `{"name":"Lake","account_id":"`+uuid.NewString()+`"}`,
		map[string]string{"wishlist_id": uuid.NewString()})
	if response.Code != http.StatusBadRequest || shelf.owner != uuid.Nil {
		t.Fatalf("status = %d", response.Code)
	}
}

func TestSignedOutRequestsAreRefused(t *testing.T) {
	handler := wishlists.NewHTTPHandler(&stubShelf{})
	for name, endpoint := range map[string]http.HandlerFunc{
		"list": handler.List, "save": handler.Save, "rename": handler.Rename, "delete": handler.Delete,
		"add": handler.AddStay, "remove": handler.RemoveStay, "everywhere": handler.RemoveEverywhere, "import": handler.Import,
	} {
		if response := call(endpoint, uuid.Nil, `{}`, nil); response.Code != http.StatusUnauthorized {
			t.Errorf("%s = %d", name, response.Code)
		}
	}
}

func TestAStayCanBeSavedWithNoBody(t *testing.T) {
	shelf := &stubShelf{}
	listingID := uuid.New()
	response := call(wishlists.NewHTTPHandler(shelf).AddStay, uuid.New(), "",
		map[string]string{"wishlist_id": uuid.NewString(), "listing_id": listingID.String()})
	if response.Code != http.StatusOK || shelf.stay.ListingID != listingID || shelf.stay.SavedAt != nil {
		t.Fatalf("status = %d stay = %+v", response.Code, shelf.stay)
	}
}

func TestErrorsCarryAStatusAndCode(t *testing.T) {
	for _, test := range []struct {
		err    error
		status int
		code   string
	}{
		{wishlists.ErrInvalidWishlist, http.StatusBadRequest, "invalid_request"},
		{wishlists.ErrInvalidName, http.StatusBadRequest, "invalid_wishlist_name"},
		{wishlists.ErrWishlistNotFound, http.StatusNotFound, "wishlist_not_found"},
		{wishlists.ErrListingNotFound, http.StatusNotFound, "listing_not_found"},
		{wishlists.ErrTooManyWishlists, http.StatusConflict, "wishlist_limit"},
		{wishlists.ErrWishlistFull, http.StatusConflict, "wishlist_full"},
		{errors.New("database password wrong"), http.StatusInternalServerError, ""},
	} {
		response := call(wishlists.NewHTTPHandler(&stubShelf{err: test.err}).Delete, uuid.New(), "",
			map[string]string{"wishlist_id": uuid.NewString()})
		var body map[string]string
		if err := json.Unmarshal(response.Body.Bytes(), &body); err != nil {
			t.Fatal(err)
		}
		if response.Code != test.status || body["code"] != test.code || strings.Contains(body["error"], "password") {
			t.Errorf("%v = %d %v", test.err, response.Code, body)
		}
	}
}

func TestMalformedIDsReadAsMissing(t *testing.T) {
	handler := wishlists.NewHTTPHandler(&stubShelf{})
	response := call(handler.Delete, uuid.New(), "", map[string]string{"wishlist_id": "nope"})
	if response.Code != http.StatusNotFound {
		t.Fatalf("wishlist = %d", response.Code)
	}
	response = call(handler.AddStay, uuid.New(), "", map[string]string{"wishlist_id": uuid.NewString(), "listing_id": "nope"})
	if response.Code != http.StatusNotFound {
		t.Fatalf("listing = %d", response.Code)
	}
}
