package wishlists_test

import (
	"context"
	"errors"
	"os"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/accountdeletion"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/BetterGuests/BetterGuests-Server/internal/wishlists"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type world struct {
	t         *testing.T
	ctx       context.Context
	pool      *pgxpool.Pool
	superuser *pgx.Conn
	service   *wishlists.WishlistService
	guest     uuid.UUID
	stranger  uuid.UUID
}

func newWorld(t *testing.T) *world {
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	t.Cleanup(cancel)
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(pool.Close)
	superuser, err := pgx.Connect(ctx, os.Getenv("TEST_SUPERUSER_DATABASE_URL"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = superuser.Close(context.Background()) })
	return &world{
		t: t, ctx: ctx, pool: pool, superuser: superuser,
		service:  wishlists.NewWishlistService(wishlists.NewPostgresWishlistStore(pool)),
		guest:    dbtest.SignedUpAccount(t, ctx, pool),
		stranger: dbtest.SignedUpAccount(t, ctx, pool),
	}
}

func (w *world) sql(statement string, args ...any) {
	w.t.Helper()
	if _, err := w.superuser.Exec(w.ctx, statement, args...); err != nil {
		w.t.Fatal(err)
	}
}

func (w *world) count(query string, args ...any) int {
	w.t.Helper()
	var count int
	if err := w.superuser.QueryRow(w.ctx, query, args...).Scan(&count); err != nil {
		w.t.Fatal(err)
	}
	return count
}

func lettersOnly(value string) string {
	return strings.Map(func(r rune) rune {
		switch {
		case r >= '0' && r <= '9':
			return 'g' + (r - '0')
		case r == '-':
			return -1
		}
		return r
	}, value)
}

func (w *world) listing(published bool) uuid.UUID {
	w.t.Helper()
	host := dbtest.SignedUpAccount(w.t, w.ctx, w.pool)
	listing, err := listings.NewListingService(listings.NewPostgresListingStore(w.pool)).CreateListing(w.ctx, host, listings.CreateListingInput{
		Title: "Saved House", Description: "A complete listing used by the wishlist integration test.",
		Address: listings.Address{Line1: "1 Saved Way " + lettersOnly(uuid.NewString()), City: "Phoenix", CountryCode: "US", Latitude: 33.4, Longitude: -112.1},
		Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		Amenities: []listings.Amenity{listings.WiFi},
	})
	if err != nil {
		w.t.Fatal(err)
	}
	if published {
		w.sql(`UPDATE app.listings SET status = 'published' WHERE id = $1`, listing.ID)
	}
	return listing.ID
}

func (w *world) create(owner uuid.UUID, name string, stays ...wishlists.SavedStay) wishlists.Wishlist {
	w.t.Helper()
	saved, _, err := w.service.Save(w.ctx, owner, uuid.New(), wishlists.Draft{Name: name, Stays: stays})
	if err != nil {
		w.t.Fatal(err)
	}
	return saved
}

func (w *world) list(owner uuid.UUID) []wishlists.Wishlist {
	w.t.Helper()
	found, err := w.service.List(w.ctx, owner)
	if err != nil {
		w.t.Fatal(err)
	}
	return found
}

func listingIDs(wishlist wishlists.Wishlist) []uuid.UUID {
	ids := []uuid.UUID{}
	for _, stay := range wishlist.Stays {
		ids = append(ids, stay.ListingID)
	}
	return ids
}

func TestWishlistsAreSavedNewestFirstAndStaysInSavedOrder(t *testing.T) {
	w := newWorld(t)
	first, second := w.listing(true), w.listing(true)
	older := w.create(w.guest, "Older")
	newer := w.create(w.guest, "Newer")
	for _, listingID := range []uuid.UUID{first, second, first} {
		if _, err := w.service.AddStay(w.ctx, w.guest, older.ID, wishlists.SavedStay{ListingID: listingID}); err != nil {
			t.Fatal(err)
		}
	}
	found := w.list(w.guest)
	if len(found) != 2 || found[0].ID != newer.ID || found[1].ID != older.ID {
		t.Fatalf("order = %+v", found)
	}
	if ids := listingIDs(found[1]); len(ids) != 2 || ids[0] != first || ids[1] != second || !found[1].Stays[0].Available {
		t.Fatalf("stays = %+v", found[1].Stays)
	}
	renamed, err := w.service.Rename(w.ctx, w.guest, older.ID, "Renamed")
	if err != nil || renamed.Name != "Renamed" || len(renamed.Stays) != 2 {
		t.Fatalf("renamed = %+v %v", renamed, err)
	}
}

func TestUndoingARemovalOrADeletionRestoresTheOldPlace(t *testing.T) {
	w := newWorld(t)
	first, second := w.listing(true), w.listing(true)
	wishlist := w.create(w.guest, "Trip")
	w.create(w.guest, "Later")
	for _, listingID := range []uuid.UUID{first, second} {
		if _, err := w.service.AddStay(w.ctx, w.guest, wishlist.ID, wishlists.SavedStay{ListingID: listingID}); err != nil {
			t.Fatal(err)
		}
	}
	before := w.list(w.guest)[1]
	if err := w.service.RemoveStay(w.ctx, w.guest, wishlist.ID, first); err != nil {
		t.Fatal(err)
	}
	restored, err := w.service.AddStay(w.ctx, w.guest, wishlist.ID, wishlists.SavedStay{ListingID: first, SavedAt: &before.Stays[0].SavedAt})
	if err != nil || listingIDs(restored)[0] != first {
		t.Fatalf("restored stay = %+v %v", restored, err)
	}

	w.sql(`UPDATE app.listings SET status = 'draft' WHERE id = $1`, second)
	for range 2 {
		if err := w.service.Delete(w.ctx, w.guest, wishlist.ID); err != nil {
			t.Fatal(err)
		}
	}
	draft := wishlists.Draft{Name: before.Name, CreatedAt: &before.CreatedAt}
	for _, stay := range before.Stays {
		draft.Stays = append(draft.Stays, wishlists.SavedStay{ListingID: stay.ListingID, SavedAt: &stay.SavedAt})
	}
	for _, wantCreated := range []bool{true, false} {
		_, created, err := w.service.Save(w.ctx, w.guest, wishlist.ID, draft)
		if err != nil || created != wantCreated {
			t.Fatalf("created = %v %v", created, err)
		}
	}
	after := w.list(w.guest)[1]
	if after.ID != wishlist.ID || !after.CreatedAt.Equal(before.CreatedAt) || len(after.Stays) != 2 || after.Stays[1].Available {
		t.Fatalf("restored list = %+v", after)
	}
}

func TestOnlyAvailableListingsCanBeNewlySaved(t *testing.T) {
	w := newWorld(t)
	wishlist := w.create(w.guest, "Trip")
	draft, takenDown, published := w.listing(false), w.listing(true), w.listing(true)
	w.sql(`INSERT INTO app.listing_suspensions (listing_id, host_id, reason, paused_by)
	       SELECT id, host_id, 'Removed by the team', 'team' FROM app.listings WHERE id = $1`, takenDown)
	for _, listingID := range []uuid.UUID{draft, takenDown, uuid.New()} {
		if _, err := w.service.AddStay(w.ctx, w.guest, wishlist.ID, wishlists.SavedStay{ListingID: listingID}); !errors.Is(err, wishlists.ErrListingNotFound) {
			t.Fatalf("%s: %v", listingID, err)
		}
	}
	if _, err := w.service.AddStay(w.ctx, w.guest, wishlist.ID, wishlists.SavedStay{ListingID: published}); err != nil {
		t.Fatal(err)
	}
	w.sql(`UPDATE app.listings SET status = 'draft' WHERE id = $1`, published)
	repeated, err := w.service.AddStay(w.ctx, w.guest, wishlist.ID, wishlists.SavedStay{ListingID: published})
	if err != nil || len(repeated.Stays) != 1 || repeated.Stays[0].Available {
		t.Fatalf("a retried save must still succeed: %+v %v", repeated, err)
	}
}

func TestADeletedListingLeavesEveryWishlist(t *testing.T) {
	w := newWorld(t)
	listingID := w.listing(true)
	w.create(w.guest, "Trip", wishlists.SavedStay{ListingID: listingID})
	w.sql(`UPDATE app.listings SET status = 'draft' WHERE id = $1`, listingID)
	var hostID uuid.UUID
	if err := w.superuser.QueryRow(w.ctx, `SELECT host_id FROM app.listings WHERE id = $1`, listingID).Scan(&hostID); err != nil {
		t.Fatal(err)
	}
	if _, err := listings.NewPostgresListingStore(w.pool).DeleteUntouched(w.ctx, hostID.String(), listingID); err != nil {
		t.Fatal(err)
	}
	if found := w.list(w.guest); len(found) != 1 || len(found[0].Stays) != 0 {
		t.Fatalf("lists = %+v", found)
	}
}

func TestRemoveEverywhereClearsOnlyThatStayForThatOwner(t *testing.T) {
	w := newWorld(t)
	gone, kept := w.listing(true), w.listing(true)
	w.create(w.guest, "One", wishlists.SavedStay{ListingID: gone}, wishlists.SavedStay{ListingID: kept})
	w.create(w.guest, "Two", wishlists.SavedStay{ListingID: gone})
	w.create(w.stranger, "Theirs", wishlists.SavedStay{ListingID: gone})
	if err := w.service.RemoveEverywhere(w.ctx, w.guest, gone); err != nil {
		t.Fatal(err)
	}
	found := w.list(w.guest)
	if len(found[0].Stays) != 0 || len(found[1].Stays) != 1 || len(w.list(w.stranger)[0].Stays) != 1 {
		t.Fatalf("lists = %+v", found)
	}
}

func TestWishlistsArePrivateToTheirOwner(t *testing.T) {
	w := newWorld(t)
	listingID := w.listing(true)
	wishlist := w.create(w.guest, "Private", wishlists.SavedStay{ListingID: listingID})

	if found := w.list(w.stranger); len(found) != 0 {
		t.Fatalf("a stranger saw %+v", found)
	}
	if _, err := w.service.Rename(w.ctx, w.stranger, wishlist.ID, "Taken"); !errors.Is(err, wishlists.ErrWishlistNotFound) {
		t.Fatalf("rename: %v", err)
	}
	if _, err := w.service.AddStay(w.ctx, w.stranger, wishlist.ID, wishlists.SavedStay{ListingID: listingID}); !errors.Is(err, wishlists.ErrWishlistNotFound) {
		t.Fatalf("add: %v", err)
	}
	if err := w.service.RemoveStay(w.ctx, w.stranger, wishlist.ID, listingID); !errors.Is(err, wishlists.ErrWishlistNotFound) {
		t.Fatalf("remove: %v", err)
	}
	if err := w.service.Delete(w.ctx, w.stranger, wishlist.ID); err != nil {
		t.Fatalf("delete: %v", err)
	}
	own, created, err := w.service.Save(w.ctx, w.stranger, wishlist.ID, wishlists.Draft{Name: "Mine"})
	if err != nil || !created || len(own.Stays) != 0 {
		t.Fatalf("the same id belongs to each account separately: %+v %v %v", own, created, err)
	}
	if found := w.list(w.guest); len(found) != 1 || found[0].Name != "Private" || len(found[0].Stays) != 1 {
		t.Fatalf("owner = %+v", found)
	}

	err = db.WithUserTx(w.ctx, w.pool, w.stranger.String(), func(tx pgx.Tx) error {
		var visible int
		if err := tx.QueryRow(w.ctx, `SELECT count(*) FROM app.wishlist_stays WHERE account_id = $1`, w.guest).Scan(&visible); err != nil {
			return err
		}
		deleted, err := tx.Exec(w.ctx, `DELETE FROM app.wishlists WHERE account_id = $1`, w.guest)
		if err != nil {
			return err
		}
		if visible != 0 || deleted.RowsAffected() != 0 {
			t.Errorf("row security let a stranger reach %d stays and delete %d lists", visible, deleted.RowsAffected())
		}
		_, err = tx.Exec(w.ctx, `INSERT INTO app.wishlist_stays (account_id, wishlist_id, listing_id, saved_at) VALUES ($1, $2, $3, now())`,
			w.guest, wishlist.ID, listingID)
		return err
	})
	if err == nil {
		t.Fatal("row security let a stranger write into another account's wishlist")
	}
}

func TestImportIsAppliedOnceEvenWhenRetried(t *testing.T) {
	w := newWorld(t)
	listingID, draft := w.listing(true), w.listing(false)
	existing := w.create(w.guest, "Already here")
	uploads := []wishlists.Upload{
		{ID: uuid.New(), Name: "Newest", ListingIDs: []uuid.UUID{listingID, uuid.New(), draft}},
		{ID: uuid.New(), Name: "Oldest"},
	}
	for range 2 {
		all, err := w.service.Import(w.ctx, w.guest, uploads)
		if err != nil {
			t.Fatal(err)
		}
		if len(all) != 3 || all[0].ID != uploads[0].ID || all[1].ID != uploads[1].ID || all[2].ID != existing.ID {
			t.Fatalf("lists = %+v", all)
		}
		if ids := listingIDs(all[0]); len(ids) != 2 || ids[0] != listingID || ids[1] != draft {
			t.Fatalf("a missing listing is dropped and a hidden one kept: %+v", ids)
		}
	}
	if err := w.service.Delete(w.ctx, w.guest, uploads[1].ID); err != nil {
		t.Fatal(err)
	}
	if err := w.service.RemoveStay(w.ctx, w.guest, uploads[0].ID, listingID); err != nil {
		t.Fatal(err)
	}
	all, err := w.service.Import(w.ctx, w.guest, uploads)
	if err != nil || len(all) != 2 || len(all[0].Stays) != 1 {
		t.Fatalf("a late retry must not bring back what was removed: %+v %v", all, err)
	}
}

func TestTheWishlistLimitHoldsAndAFailedImportChangesNothing(t *testing.T) {
	w := newWorld(t)
	w.sql(`INSERT INTO app.wishlists (account_id, id, name, created_at)
	       SELECT $1, gen_random_uuid(), 'List ' || n, now() FROM generate_series(1, $2::int) AS n`, w.guest, wishlists.MaxWishlists-1)
	var group sync.WaitGroup
	results := make([]error, 4)
	for index := range results {
		group.Add(1)
		go func() {
			defer group.Done()
			_, _, results[index] = w.service.Save(w.ctx, w.guest, uuid.New(), wishlists.Draft{Name: "Race"})
		}()
	}
	group.Wait()
	succeeded := 0
	for _, err := range results {
		if err == nil {
			succeeded++
		} else if !errors.Is(err, wishlists.ErrTooManyWishlists) {
			t.Fatal(err)
		}
	}
	if succeeded != 1 {
		t.Fatalf("%d saves got past the limit", succeeded)
	}
	full := w.list(w.guest)[0]
	if _, _, err := w.service.Save(w.ctx, w.guest, full.ID, wishlists.Draft{Name: "Still editable"}); err != nil {
		t.Fatal(err)
	}
	upload := []wishlists.Upload{{ID: uuid.New(), Name: "One too many"}}
	if _, err := w.service.Import(w.ctx, w.guest, upload); !errors.Is(err, wishlists.ErrTooManyWishlists) {
		t.Fatal(err)
	}
	if receipts := w.count(`SELECT count(*) FROM app.wishlist_imports WHERE account_id = $1`, w.guest); receipts != 0 {
		t.Fatalf("receipts = %d", receipts)
	}
	if err := w.service.Delete(w.ctx, w.guest, full.ID); err != nil {
		t.Fatal(err)
	}
	if all, err := w.service.Import(w.ctx, w.guest, upload); err != nil || len(all) != wishlists.MaxWishlists {
		t.Fatalf("the retry must succeed once there is room: %d %v", len(all), err)
	}
}

func TestAWishlistCannotHoldMoreThanItsLimit(t *testing.T) {
	w := newWorld(t)
	wishlist := w.create(w.guest, "Full")
	template, extra := w.listing(true), w.listing(true)
	columns := `id, host_id, title, description, address_line1, city, country_code, latitude, longitude,
		listing_type, property_type, max_guests, minimum_age_to_book, bedrooms, beds, bathrooms, status, created_at, updated_at`
	w.sql(`INSERT INTO app.listings (`+columns+`)
	       SELECT gen_random_uuid(), host_id, title, description, 'Filler ' || gen_random_uuid(), city, country_code, latitude, longitude,
	              listing_type, property_type, max_guests, minimum_age_to_book, bedrooms, beds, bathrooms, 'published', created_at, updated_at
	       FROM app.listings, generate_series(1, $2::int) WHERE id = $1`, template, wishlists.MaxStaysPerWishlist-1)
	w.sql(`INSERT INTO app.wishlist_stays (account_id, wishlist_id, listing_id, saved_at)
	       SELECT $1, $2, l.id, now() FROM app.listings l
	       WHERE l.host_id = (SELECT host_id FROM app.listings WHERE id = $3)`, w.guest, wishlist.ID, template)
	if _, err := w.service.AddStay(w.ctx, w.guest, wishlist.ID, wishlists.SavedStay{ListingID: extra}); !errors.Is(err, wishlists.ErrWishlistFull) {
		t.Fatal(err)
	}
	if _, err := w.service.AddStay(w.ctx, w.guest, wishlist.ID, wishlists.SavedStay{ListingID: template}); err != nil {
		t.Fatalf("a retried save on a full list must succeed: %v", err)
	}
}

func TestAStaySavedWhileItsWishlistIsBeingDeletedReadsAsNotFound(t *testing.T) {
	w := newWorld(t)
	wishlist := w.create(w.guest, "Going")
	listingID := w.listing(true)
	deletion, err := w.superuser.Begin(w.ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = deletion.Rollback(context.Background()) }()
	if _, err := deletion.Exec(w.ctx, `DELETE FROM app.wishlists WHERE account_id = $1 AND id = $2`, w.guest, wishlist.ID); err != nil {
		t.Fatal(err)
	}
	result := make(chan error, 1)
	go func() {
		_, err := w.service.AddStay(w.ctx, w.guest, wishlist.ID, wishlists.SavedStay{ListingID: listingID})
		result <- err
	}()
	for blocked := false; !blocked; time.Sleep(10 * time.Millisecond) {
		if err := deletion.QueryRow(w.ctx,
			`SELECT EXISTS (SELECT 1 FROM pg_locks WHERE NOT granted)`).Scan(&blocked); err != nil {
			t.Fatal(err)
		}
	}
	if err := deletion.Commit(w.ctx); err != nil {
		t.Fatal(err)
	}
	if err := <-result; !errors.Is(err, wishlists.ErrWishlistNotFound) {
		t.Fatal(err)
	}
}

func TestDeletingTheAccountErasesItsWishlists(t *testing.T) {
	w := newWorld(t)
	listingID := w.listing(true)
	w.create(w.stranger, "Theirs", wishlists.SavedStay{ListingID: listingID})
	if _, err := w.service.Import(w.ctx, w.guest, []wishlists.Upload{{ID: uuid.New(), Name: "Mine", ListingIDs: []uuid.UUID{listingID}}}); err != nil {
		t.Fatal(err)
	}
	if err := accountdeletion.NewPostgresAccountDeletionStore(w.pool).DeleteData(w.ctx, w.guest, nil); err != nil {
		t.Fatal(err)
	}
	for _, table := range []string{"wishlists", "wishlist_stays", "wishlist_imports"} {
		if left := w.count(`SELECT count(*) FROM app.`+table+` WHERE account_id = $1`, w.guest); left != 0 {
			t.Errorf("%s kept %d rows", table, left)
		}
	}
	if len(w.list(w.stranger)) != 1 {
		t.Fatal("another account lost its wishlist")
	}
	if _, _, err := w.service.Save(w.ctx, w.guest, uuid.New(), wishlists.Draft{Name: "Late"}); err == nil {
		t.Fatal("a deleted account must not gain a wishlist")
	}
}
