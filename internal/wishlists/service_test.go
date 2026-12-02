package wishlists

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
)

type recordingStore struct {
	Store
	saved    Wishlist
	imported []Wishlist
	renamed  string
	added    Stay
}

func (store *recordingStore) Save(_ context.Context, _ uuid.UUID, wishlist Wishlist) (Wishlist, bool, error) {
	store.saved = wishlist
	return wishlist, true, nil
}

func (store *recordingStore) Import(_ context.Context, _ uuid.UUID, wishlists []Wishlist) ([]Wishlist, error) {
	store.imported = wishlists
	return wishlists, nil
}

func (store *recordingStore) Rename(_ context.Context, _, _ uuid.UUID, name string) (Wishlist, error) {
	store.renamed = name
	return Wishlist{}, nil
}

func (store *recordingStore) AddStay(_ context.Context, _, _ uuid.UUID, stay Stay) (Wishlist, error) {
	store.added = stay
	return Wishlist{}, nil
}

var fixedNow = time.Date(2026, 11, 30, 12, 0, 0, 0, time.UTC)

func newService() (*WishlistService, *recordingStore) {
	store := &recordingStore{}
	service := NewWishlistService(store)
	service.now = func() time.Time { return fixedNow }
	return service, store
}

func TestNamesAreTidiedAndBounded(t *testing.T) {
	cases := []struct {
		name  string
		given string
		want  string
		err   error
	}{
		{name: "spaces collapse", given: "  Lake \n\t trips  ", want: "Lake trips"},
		{name: "control characters are dropped", given: "Lake\x00 trips\x07", want: "Lake trips"},
		{name: "fifty letters fit", given: strings.Repeat("é", 50), want: strings.Repeat("é", 50)},
		{name: "fifty one letters are refused", given: strings.Repeat("a", 51), err: ErrInvalidName},
		{name: "blank is refused", given: " \n ", err: ErrInvalidName},
	}
	for _, test := range cases {
		t.Run(test.name, func(t *testing.T) {
			service, store := newService()
			_, err := service.Rename(context.Background(), uuid.New(), uuid.New(), test.given)
			if !errors.Is(err, test.err) || store.renamed != test.want {
				t.Fatalf("name = %q err = %v", store.renamed, err)
			}
		})
	}
}

func TestSaveKeepsPastTimesAndRefusesFutureOnes(t *testing.T) {
	service, store := newService()
	earlier, later := fixedNow.Add(-time.Hour), fixedNow.Add(time.Hour)
	kept, ahead := uuid.New(), uuid.New()
	_, _, err := service.Save(context.Background(), uuid.New(), uuid.New(), Draft{
		Name: "Lake", CreatedAt: &later,
		Stays: []SavedStay{{ListingID: kept, SavedAt: &earlier}, {ListingID: ahead, SavedAt: &later}, {ListingID: kept}},
	})
	if err != nil {
		t.Fatal(err)
	}
	if !store.saved.CreatedAt.Equal(fixedNow) || len(store.saved.Stays) != 2 {
		t.Fatalf("saved = %+v", store.saved)
	}
	if !store.saved.Stays[0].SavedAt.Equal(earlier) || !store.saved.Stays[1].SavedAt.Equal(fixedNow) {
		t.Fatalf("stays = %+v", store.saved.Stays)
	}
}

func TestAddingAStayWithoutATimeUsesNow(t *testing.T) {
	service, store := newService()
	if _, err := service.AddStay(context.Background(), uuid.New(), uuid.New(), SavedStay{ListingID: uuid.New()}); err != nil {
		t.Fatal(err)
	}
	if !store.added.SavedAt.Equal(fixedNow) {
		t.Fatalf("saved at = %v", store.added.SavedAt)
	}
}

func TestImportKeepsTheUploadedOrder(t *testing.T) {
	service, store := newService()
	first, second := uuid.New(), uuid.New()
	_, err := service.Import(context.Background(), uuid.New(), []Upload{
		{ID: uuid.New(), Name: strings.Repeat("a", 80), ListingIDs: []uuid.UUID{first, second, first}},
		{ID: uuid.New(), Name: "Older"},
	})
	if err != nil {
		t.Fatal(err)
	}
	newest, older := store.imported[0], store.imported[1]
	if !newest.CreatedAt.After(older.CreatedAt) || len(newest.Name) != MaxNameRunes {
		t.Fatalf("lists = %+v", store.imported)
	}
	if len(newest.Stays) != 2 || newest.Stays[0].ListingID != first || !newest.Stays[1].SavedAt.After(newest.Stays[0].SavedAt) {
		t.Fatalf("stays = %+v", newest.Stays)
	}
}

func TestImportRefusesBadUploads(t *testing.T) {
	repeated := uuid.New()
	crowded := make([]uuid.UUID, MaxStaysPerWishlist+1)
	cases := []struct {
		name    string
		uploads []Upload
		err     error
	}{
		{name: "nothing", err: ErrInvalidWishlist},
		{name: "missing id", uploads: []Upload{{Name: "Lake"}}, err: ErrInvalidWishlist},
		{name: "repeated id", uploads: []Upload{{ID: repeated, Name: "Lake"}, {ID: repeated, Name: "Hill"}}, err: ErrInvalidWishlist},
		{name: "blank name", uploads: []Upload{{ID: uuid.New()}}, err: ErrInvalidName},
		{name: "too many lists", uploads: make([]Upload, MaxWishlists+1), err: ErrTooManyWishlists},
		{name: "too many stays", uploads: []Upload{{ID: uuid.New(), Name: "Lake", ListingIDs: crowded}}, err: ErrWishlistFull},
		{name: "empty listing id", uploads: []Upload{{ID: uuid.New(), Name: "Lake", ListingIDs: []uuid.UUID{uuid.Nil}}}, err: ErrInvalidWishlist},
	}
	for _, test := range cases {
		t.Run(test.name, func(t *testing.T) {
			service, store := newService()
			_, err := service.Import(context.Background(), uuid.New(), test.uploads)
			if !errors.Is(err, test.err) || store.imported != nil {
				t.Fatalf("err = %v stored = %v", err, store.imported)
			}
		})
	}
}
