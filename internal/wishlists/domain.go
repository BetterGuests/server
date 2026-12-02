package wishlists

import (
	"context"
	"errors"
	"time"

	"github.com/google/uuid"
)

const (
	MaxNameRunes        = 50
	MaxWishlists        = 100
	MaxStaysPerWishlist = 500
	maxRequestBodyBytes = 3 << 20
)

const (
	codeInvalidRequest   = "invalid_request"
	codeInvalidName      = "invalid_wishlist_name"
	codeRequestTooLarge  = "request_too_large"
	codeWishlistNotFound = "wishlist_not_found"
	codeListingNotFound  = "listing_not_found"
	codeWishlistLimit    = "wishlist_limit"
	codeWishlistFull     = "wishlist_full"
)

var (
	ErrInvalidWishlist  = errors.New("that wishlist is not valid")
	ErrInvalidName      = errors.New("give your wishlist a name of 50 characters or fewer")
	ErrWishlistNotFound = errors.New("that wishlist was not found")
	ErrListingNotFound  = errors.New("that stay was not found")
	ErrTooManyWishlists = errors.New("you can keep up to 100 wishlists")
	ErrWishlistFull     = errors.New("a wishlist can hold up to 500 stays")
)

type Stay struct {
	ListingID uuid.UUID `json:"listing_id"`
	SavedAt   time.Time `json:"saved_at"`
	Available bool      `json:"available"`
}

type Wishlist struct {
	ID        uuid.UUID `json:"id"`
	Name      string    `json:"name"`
	CreatedAt time.Time `json:"created_at"`
	Stays     []Stay    `json:"stays"`
}

type SavedStay struct {
	ListingID uuid.UUID  `json:"listing_id"`
	SavedAt   *time.Time `json:"saved_at"`
}

type Draft struct {
	Name      string      `json:"name"`
	CreatedAt *time.Time  `json:"created_at"`
	Stays     []SavedStay `json:"stays"`
}

type Upload struct {
	ID         uuid.UUID   `json:"id"`
	Name       string      `json:"name"`
	ListingIDs []uuid.UUID `json:"listing_ids"`
}

type Store interface {
	List(ctx context.Context, ownerID uuid.UUID) ([]Wishlist, error)
	Save(ctx context.Context, ownerID uuid.UUID, wishlist Wishlist) (Wishlist, bool, error)
	Rename(ctx context.Context, ownerID, wishlistID uuid.UUID, name string) (Wishlist, error)
	Delete(ctx context.Context, ownerID, wishlistID uuid.UUID) error
	AddStay(ctx context.Context, ownerID, wishlistID uuid.UUID, stay Stay) (Wishlist, error)
	RemoveStay(ctx context.Context, ownerID, wishlistID, listingID uuid.UUID) error
	RemoveEverywhere(ctx context.Context, ownerID, listingID uuid.UUID) error
	Import(ctx context.Context, ownerID uuid.UUID, wishlists []Wishlist) ([]Wishlist, error)
}

type Shelf interface {
	List(ctx context.Context, ownerID uuid.UUID) ([]Wishlist, error)
	Save(ctx context.Context, ownerID, wishlistID uuid.UUID, draft Draft) (Wishlist, bool, error)
	Rename(ctx context.Context, ownerID, wishlistID uuid.UUID, name string) (Wishlist, error)
	Delete(ctx context.Context, ownerID, wishlistID uuid.UUID) error
	AddStay(ctx context.Context, ownerID, wishlistID uuid.UUID, stay SavedStay) (Wishlist, error)
	RemoveStay(ctx context.Context, ownerID, wishlistID, listingID uuid.UUID) error
	RemoveEverywhere(ctx context.Context, ownerID, listingID uuid.UUID) error
	Import(ctx context.Context, ownerID uuid.UUID, uploads []Upload) ([]Wishlist, error)
}
