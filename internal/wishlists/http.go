package wishlists

import (
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

type HTTPHandler struct {
	shelf Shelf
}

type RenameRequest struct {
	Name string `json:"name"`
}

type AddStayRequest struct {
	SavedAt *time.Time `json:"saved_at"`
}

type ImportRequest struct {
	Wishlists []Upload `json:"wishlists"`
}

func NewHTTPHandler(shelf Shelf) *HTTPHandler {
	return &HTTPHandler{shelf: shelf}
}

func (handler *HTTPHandler) List(w http.ResponseWriter, r *http.Request) {
	ownerID, ok := authenticated(w, r)
	if !ok {
		return
	}
	found, err := handler.shelf.List(r.Context(), ownerID)
	if err != nil {
		fail(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string][]Wishlist{"wishlists": found})
}

func (handler *HTTPHandler) Save(w http.ResponseWriter, r *http.Request) {
	ownerID, ok := authenticated(w, r)
	if !ok {
		return
	}
	wishlistID, err := uuid.Parse(r.PathValue("wishlist_id"))
	if err != nil {
		fail(w, ErrInvalidWishlist)
		return
	}
	var draft Draft
	if !decode(w, r, &draft) {
		return
	}
	saved, created, err := handler.shelf.Save(r.Context(), ownerID, wishlistID, draft)
	if err != nil {
		fail(w, err)
		return
	}
	status := http.StatusOK
	if created {
		status = http.StatusCreated
	}
	writeWishlist(w, status, saved)
}

func (handler *HTTPHandler) Rename(w http.ResponseWriter, r *http.Request) {
	ownerID, wishlistID, ok := ownerAndWishlist(w, r)
	if !ok {
		return
	}
	var request RenameRequest
	if !decode(w, r, &request) {
		return
	}
	renamed, err := handler.shelf.Rename(r.Context(), ownerID, wishlistID, request.Name)
	if err != nil {
		fail(w, err)
		return
	}
	writeWishlist(w, http.StatusOK, renamed)
}

func (handler *HTTPHandler) Delete(w http.ResponseWriter, r *http.Request) {
	ownerID, wishlistID, ok := ownerAndWishlist(w, r)
	if !ok {
		return
	}
	finish(w, handler.shelf.Delete(r.Context(), ownerID, wishlistID))
}

func (handler *HTTPHandler) AddStay(w http.ResponseWriter, r *http.Request) {
	ownerID, wishlistID, ok := ownerAndWishlist(w, r)
	if !ok {
		return
	}
	listingID, ok := listing(w, r)
	if !ok {
		return
	}
	var request AddStayRequest
	if r.ContentLength != 0 && !decode(w, r, &request) {
		return
	}
	updated, err := handler.shelf.AddStay(r.Context(), ownerID, wishlistID, SavedStay{ListingID: listingID, SavedAt: request.SavedAt})
	if err != nil {
		fail(w, err)
		return
	}
	writeWishlist(w, http.StatusOK, updated)
}

func (handler *HTTPHandler) RemoveStay(w http.ResponseWriter, r *http.Request) {
	ownerID, wishlistID, ok := ownerAndWishlist(w, r)
	if !ok {
		return
	}
	listingID, ok := listing(w, r)
	if !ok {
		return
	}
	finish(w, handler.shelf.RemoveStay(r.Context(), ownerID, wishlistID, listingID))
}

func (handler *HTTPHandler) RemoveEverywhere(w http.ResponseWriter, r *http.Request) {
	ownerID, ok := authenticated(w, r)
	if !ok {
		return
	}
	listingID, ok := listing(w, r)
	if !ok {
		return
	}
	finish(w, handler.shelf.RemoveEverywhere(r.Context(), ownerID, listingID))
}

func (handler *HTTPHandler) Import(w http.ResponseWriter, r *http.Request) {
	ownerID, ok := authenticated(w, r)
	if !ok {
		return
	}
	var request ImportRequest
	if !decode(w, r, &request) {
		return
	}
	all, err := handler.shelf.Import(r.Context(), ownerID, request.Wishlists)
	if err != nil {
		fail(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string][]Wishlist{"wishlists": all})
}

func authenticated(w http.ResponseWriter, r *http.Request) (uuid.UUID, bool) {
	accountID, ok := accounts.UserID(r.Context())
	if !ok {
		writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
	}
	return accountID, ok
}

func ownerAndWishlist(w http.ResponseWriter, r *http.Request) (ownerID, wishlistID uuid.UUID, ok bool) {
	ownerID, ok = authenticated(w, r)
	if !ok {
		return uuid.Nil, uuid.Nil, false
	}
	wishlistID, err := uuid.Parse(r.PathValue("wishlist_id"))
	if err != nil {
		fail(w, ErrWishlistNotFound)
		return uuid.Nil, uuid.Nil, false
	}
	return ownerID, wishlistID, true
}

func listing(w http.ResponseWriter, r *http.Request) (uuid.UUID, bool) {
	listingID, err := uuid.Parse(r.PathValue("listing_id"))
	if err != nil {
		fail(w, ErrListingNotFound)
		return uuid.Nil, false
	}
	return listingID, true
}

func decode(w http.ResponseWriter, r *http.Request, into any) bool {
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxRequestBodyBytes))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(into); err != nil {
		var tooLarge *http.MaxBytesError
		if errors.As(err, &tooLarge) {
			writeError(w, http.StatusRequestEntityTooLarge, codeRequestTooLarge, "that request is too large")
			return false
		}
		writeError(w, http.StatusBadRequest, codeInvalidRequest, "invalid JSON request")
		return false
	}
	if err := decoder.Decode(&struct{}{}); err != io.EOF {
		writeError(w, http.StatusBadRequest, codeInvalidRequest, "request body must contain one JSON object")
		return false
	}
	return true
}

func finish(w http.ResponseWriter, err error) {
	if err != nil {
		fail(w, err)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func fail(w http.ResponseWriter, err error) {
	for _, known := range []struct {
		err    error
		status int
		code   string
	}{
		{ErrInvalidWishlist, http.StatusBadRequest, codeInvalidRequest},
		{ErrInvalidName, http.StatusBadRequest, codeInvalidName},
		{ErrWishlistNotFound, http.StatusNotFound, codeWishlistNotFound},
		{ErrListingNotFound, http.StatusNotFound, codeListingNotFound},
		{ErrTooManyWishlists, http.StatusConflict, codeWishlistLimit},
		{ErrWishlistFull, http.StatusConflict, codeWishlistFull},
	} {
		if errors.Is(err, known.err) {
			writeError(w, known.status, known.code, known.err.Error())
			return
		}
	}
	slog.Error("Wishlist request", "error", err)
	writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "something went wrong"})
}

func writeWishlist(w http.ResponseWriter, status int, wishlist Wishlist) {
	writeJSON(w, status, map[string]Wishlist{"wishlist": wishlist})
}

func writeError(w http.ResponseWriter, status int, code, message string) {
	writeJSON(w, status, map[string]string{"error": message, "code": code})
}

func writeJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}
