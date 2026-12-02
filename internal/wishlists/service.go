package wishlists

import (
	"context"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/google/uuid"
)

const storedTimeStep = time.Microsecond

type WishlistService struct {
	store Store
	now   func() time.Time
}

func NewWishlistService(store Store) *WishlistService {
	return &WishlistService{store: store, now: time.Now}
}

func (service *WishlistService) List(ctx context.Context, ownerID uuid.UUID) ([]Wishlist, error) {
	return service.store.List(ctx, ownerID)
}

func (service *WishlistService) Save(ctx context.Context, ownerID, wishlistID uuid.UUID, draft Draft) (Wishlist, bool, error) {
	if wishlistID == uuid.Nil {
		return Wishlist{}, false, ErrInvalidWishlist
	}
	name, err := validName(cleanName(draft.Name))
	if err != nil {
		return Wishlist{}, false, err
	}
	if len(draft.Stays) > MaxStaysPerWishlist {
		return Wishlist{}, false, ErrWishlistFull
	}
	now := service.currentTime()
	stays := make([]Stay, 0, len(draft.Stays))
	seen := make(map[uuid.UUID]bool, len(draft.Stays))
	for index, saved := range draft.Stays {
		if saved.ListingID == uuid.Nil {
			return Wishlist{}, false, ErrInvalidWishlist
		}
		if seen[saved.ListingID] {
			continue
		}
		seen[saved.ListingID] = true
		inListOrder := now.Add(-time.Duration(len(draft.Stays)-1-index) * storedTimeStep)
		stays = append(stays, Stay{ListingID: saved.ListingID, SavedAt: pastTimeOr(saved.SavedAt, inListOrder, now)})
	}
	return service.store.Save(ctx, ownerID, Wishlist{
		ID: wishlistID, Name: name, CreatedAt: pastTimeOr(draft.CreatedAt, now, now), Stays: stays,
	})
}

func (service *WishlistService) Rename(ctx context.Context, ownerID, wishlistID uuid.UUID, name string) (Wishlist, error) {
	cleaned, err := validName(cleanName(name))
	if err != nil {
		return Wishlist{}, err
	}
	return service.store.Rename(ctx, ownerID, wishlistID, cleaned)
}

func (service *WishlistService) Delete(ctx context.Context, ownerID, wishlistID uuid.UUID) error {
	return service.store.Delete(ctx, ownerID, wishlistID)
}

func (service *WishlistService) AddStay(ctx context.Context, ownerID, wishlistID uuid.UUID, saved SavedStay) (Wishlist, error) {
	now := service.currentTime()
	return service.store.AddStay(ctx, ownerID, wishlistID, Stay{
		ListingID: saved.ListingID, SavedAt: pastTimeOr(saved.SavedAt, now, now),
	})
}

func (service *WishlistService) RemoveStay(ctx context.Context, ownerID, wishlistID, listingID uuid.UUID) error {
	return service.store.RemoveStay(ctx, ownerID, wishlistID, listingID)
}

func (service *WishlistService) RemoveEverywhere(ctx context.Context, ownerID, listingID uuid.UUID) error {
	return service.store.RemoveEverywhere(ctx, ownerID, listingID)
}

func (service *WishlistService) Import(ctx context.Context, ownerID uuid.UUID, uploads []Upload) ([]Wishlist, error) {
	if len(uploads) == 0 {
		return nil, ErrInvalidWishlist
	}
	if len(uploads) > MaxWishlists {
		return nil, ErrTooManyWishlists
	}
	now := service.currentTime()
	wishlists := make([]Wishlist, 0, len(uploads))
	seen := make(map[uuid.UUID]bool, len(uploads))
	for position, upload := range uploads {
		if upload.ID == uuid.Nil || seen[upload.ID] {
			return nil, ErrInvalidWishlist
		}
		seen[upload.ID] = true
		name, err := validName(shortenName(cleanName(upload.Name)))
		if err != nil {
			return nil, err
		}
		stays, err := uploadedStays(upload.ListingIDs, now)
		if err != nil {
			return nil, err
		}
		wishlists = append(wishlists, Wishlist{
			ID: upload.ID, Name: name, CreatedAt: now.Add(-time.Duration(position) * storedTimeStep), Stays: stays,
		})
	}
	return service.store.Import(ctx, ownerID, wishlists)
}

func uploadedStays(listingIDs []uuid.UUID, now time.Time) ([]Stay, error) {
	if len(listingIDs) > MaxStaysPerWishlist {
		return nil, ErrWishlistFull
	}
	stays := make([]Stay, 0, len(listingIDs))
	seen := make(map[uuid.UUID]bool, len(listingIDs))
	for index, listingID := range listingIDs {
		if listingID == uuid.Nil {
			return nil, ErrInvalidWishlist
		}
		if seen[listingID] {
			continue
		}
		seen[listingID] = true
		savedAt := now.Add(-time.Duration(len(listingIDs)-1-index) * storedTimeStep)
		stays = append(stays, Stay{ListingID: listingID, SavedAt: savedAt})
	}
	return stays, nil
}

func (service *WishlistService) currentTime() time.Time {
	return service.now().UTC().Truncate(storedTimeStep)
}

func pastTimeOr(claimed *time.Time, fallback, now time.Time) time.Time {
	if claimed == nil || claimed.IsZero() {
		return fallback
	}
	if claimed.After(now) {
		return now
	}
	return claimed.UTC().Truncate(storedTimeStep)
}

func cleanName(name string) string {
	visible := strings.Map(func(letter rune) rune {
		if unicode.IsControl(letter) && !unicode.IsSpace(letter) {
			return -1
		}
		return letter
	}, name)
	return strings.Join(strings.Fields(visible), " ")
}

func shortenName(name string) string {
	letters := []rune(name)
	if len(letters) <= MaxNameRunes {
		return name
	}
	return strings.TrimSpace(string(letters[:MaxNameRunes]))
}

func validName(name string) (string, error) {
	if name == "" || utf8.RuneCountInString(name) > MaxNameRunes {
		return "", ErrInvalidName
	}
	return name, nil
}
