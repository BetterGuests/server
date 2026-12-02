package wishlists

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"
)

const ensureAccount = `INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING`

const (
	foreignKeyViolationCode = "23503"
	checkViolationCode      = "23514"

	wishlistsConstraint = "wishlists_per_account"
	importsConstraint   = "wishlist_imports_per_account"
	staysConstraint     = "wishlist_stays_per_wishlist"
	listingConstraint   = "wishlist_stays_listing_id_fkey"
	ownListConstraint   = "wishlist_stays_account_id_wishlist_id_fkey"
)

const availableListing = `EXISTS (
	SELECT 1 FROM app.listings l
	WHERE l.id = %s AND l.status = 'published' AND NOT app.listing_taken_down(l.id))`

type PostgresWishlistStore struct {
	DB *pgxpool.Pool
}

func NewPostgresWishlistStore(pool *pgxpool.Pool) *PostgresWishlistStore {
	return &PostgresWishlistStore{DB: pool}
}

func (store *PostgresWishlistStore) asOwner(ctx context.Context, ownerID uuid.UUID, operation string, fn func(pgx.Tx) error) error {
	if err := db.WithUserTx(ctx, store.DB, ownerID.String(), fn); err != nil {
		return fmt.Errorf("%s: %w", operation, translate(err))
	}
	return nil
}

func translate(err error) error {
	var pgError *pgconn.PgError
	if !errors.As(err, &pgError) {
		return err
	}
	switch {
	case pgError.Code == checkViolationCode && (pgError.ConstraintName == wishlistsConstraint || pgError.ConstraintName == importsConstraint):
		return ErrTooManyWishlists
	case pgError.Code == checkViolationCode && pgError.ConstraintName == staysConstraint:
		return ErrWishlistFull
	case pgError.Code == foreignKeyViolationCode && pgError.ConstraintName == listingConstraint:
		return ErrListingNotFound
	case pgError.Code == foreignKeyViolationCode && pgError.ConstraintName == ownListConstraint:
		return ErrWishlistNotFound
	}
	return err
}

func (store *PostgresWishlistStore) List(ctx context.Context, ownerID uuid.UUID) ([]Wishlist, error) {
	var found []Wishlist
	err := store.asOwner(ctx, ownerID, "list wishlists", func(tx pgx.Tx) error {
		var err error
		found, err = selectWishlists(ctx, tx, ownerID, uuid.Nil)
		return err
	})
	return found, err
}

func (store *PostgresWishlistStore) Save(ctx context.Context, ownerID uuid.UUID, wishlist Wishlist) (Wishlist, bool, error) {
	var saved Wishlist
	var created bool
	err := store.asOwner(ctx, ownerID, "save wishlist", func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, ensureAccount, ownerID); err != nil {
			return fmt.Errorf("ensure account: %w", err)
		}
		var err error
		if created, err = insertWishlist(ctx, tx, ownerID, wishlist); err != nil {
			return err
		}
		if !created {
			if _, err := tx.Exec(ctx,
				`UPDATE app.wishlists SET name = $3 WHERE account_id = $1 AND id = $2`,
				ownerID, wishlist.ID, wishlist.Name); err != nil {
				return fmt.Errorf("update wishlist: %w", err)
			}
		}
		if err := insertStays(ctx, tx, ownerID, wishlist.ID, wishlist.Stays); err != nil {
			return err
		}
		saved, err = selectWishlist(ctx, tx, ownerID, wishlist.ID)
		return err
	})
	if err != nil {
		return Wishlist{}, false, err
	}
	return saved, created, nil
}

func (store *PostgresWishlistStore) Rename(ctx context.Context, ownerID, wishlistID uuid.UUID, name string) (Wishlist, error) {
	var renamed Wishlist
	err := store.asOwner(ctx, ownerID, "rename wishlist", func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx,
			`UPDATE app.wishlists SET name = $3 WHERE account_id = $1 AND id = $2`,
			ownerID, wishlistID, name); err != nil {
			return err
		}
		var err error
		renamed, err = selectWishlist(ctx, tx, ownerID, wishlistID)
		return err
	})
	return renamed, err
}

func (store *PostgresWishlistStore) Delete(ctx context.Context, ownerID, wishlistID uuid.UUID) error {
	return store.asOwner(ctx, ownerID, "delete wishlist", func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `DELETE FROM app.wishlists WHERE account_id = $1 AND id = $2`, ownerID, wishlistID)
		return err
	})
}

func (store *PostgresWishlistStore) AddStay(ctx context.Context, ownerID, wishlistID uuid.UUID, stay Stay) (Wishlist, error) {
	var updated Wishlist
	err := store.asOwner(ctx, ownerID, "save stay", func(tx pgx.Tx) error {
		if _, err := selectWishlist(ctx, tx, ownerID, wishlistID); err != nil {
			return err
		}
		if _, err := tx.Exec(ctx,
			`INSERT INTO app.wishlist_stays (account_id, wishlist_id, listing_id, saved_at)
			 SELECT $1, $2, $3, $4
			 WHERE `+fmt.Sprintf(availableListing, "$3")+`
			 ON CONFLICT (account_id, wishlist_id, listing_id) DO NOTHING`,
			ownerID, wishlistID, stay.ListingID, stay.SavedAt); err != nil {
			return err
		}
		var err error
		if updated, err = selectWishlist(ctx, tx, ownerID, wishlistID); err != nil {
			return err
		}
		for _, saved := range updated.Stays {
			if saved.ListingID == stay.ListingID {
				return nil
			}
		}
		return ErrListingNotFound
	})
	if err != nil {
		return Wishlist{}, err
	}
	return updated, nil
}

func (store *PostgresWishlistStore) RemoveStay(ctx context.Context, ownerID, wishlistID, listingID uuid.UUID) error {
	return store.asOwner(ctx, ownerID, "remove stay", func(tx pgx.Tx) error {
		if _, err := selectWishlist(ctx, tx, ownerID, wishlistID); err != nil {
			return err
		}
		_, err := tx.Exec(ctx,
			`DELETE FROM app.wishlist_stays WHERE account_id = $1 AND wishlist_id = $2 AND listing_id = $3`,
			ownerID, wishlistID, listingID)
		return err
	})
}

func (store *PostgresWishlistStore) RemoveEverywhere(ctx context.Context, ownerID, listingID uuid.UUID) error {
	return store.asOwner(ctx, ownerID, "remove stay from every wishlist", func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx,
			`DELETE FROM app.wishlist_stays WHERE account_id = $1 AND listing_id = $2`, ownerID, listingID)
		return err
	})
}

func (store *PostgresWishlistStore) Import(ctx context.Context, ownerID uuid.UUID, wishlists []Wishlist) ([]Wishlist, error) {
	var all []Wishlist
	err := store.asOwner(ctx, ownerID, "import wishlists", func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, ensureAccount, ownerID); err != nil {
			return fmt.Errorf("ensure account: %w", err)
		}
		for _, wishlist := range wishlists {
			receipt, err := tx.Exec(ctx,
				`INSERT INTO app.wishlist_imports (account_id, wishlist_id) VALUES ($1, $2)
				 ON CONFLICT (account_id, wishlist_id) DO NOTHING`, ownerID, wishlist.ID)
			if err != nil {
				return fmt.Errorf("record import: %w", err)
			}
			if receipt.RowsAffected() == 0 {
				continue
			}
			if _, err := insertWishlist(ctx, tx, ownerID, wishlist); err != nil {
				return err
			}
			if err := insertStays(ctx, tx, ownerID, wishlist.ID, wishlist.Stays); err != nil {
				return err
			}
		}
		var err error
		all, err = selectWishlists(ctx, tx, ownerID, uuid.Nil)
		return err
	})
	if err != nil {
		return nil, err
	}
	return all, nil
}

func insertWishlist(ctx context.Context, tx pgx.Tx, ownerID uuid.UUID, wishlist Wishlist) (bool, error) {
	inserted, err := tx.Exec(ctx,
		`INSERT INTO app.wishlists (account_id, id, name, created_at) VALUES ($1, $2, $3, $4)
		 ON CONFLICT (account_id, id) DO NOTHING`,
		ownerID, wishlist.ID, wishlist.Name, wishlist.CreatedAt)
	if err != nil {
		return false, fmt.Errorf("insert wishlist: %w", err)
	}
	return inserted.RowsAffected() == 1, nil
}

func insertStays(ctx context.Context, tx pgx.Tx, ownerID, wishlistID uuid.UUID, stays []Stay) error {
	if len(stays) == 0 {
		return nil
	}
	listingIDs := make([]uuid.UUID, len(stays))
	savedAt := make([]time.Time, len(stays))
	for index, stay := range stays {
		listingIDs[index], savedAt[index] = stay.ListingID, stay.SavedAt
	}
	if _, err := tx.Exec(ctx,
		`INSERT INTO app.wishlist_stays (account_id, wishlist_id, listing_id, saved_at)
		 SELECT $1, $2, uploaded.listing_id, uploaded.saved_at
		 FROM unnest($3::uuid[], $4::timestamptz[]) AS uploaded (listing_id, saved_at)
		 WHERE app.listing_exists(uploaded.listing_id)
		 ON CONFLICT (account_id, wishlist_id, listing_id) DO NOTHING`,
		ownerID, wishlistID, listingIDs, savedAt); err != nil {
		return fmt.Errorf("insert wishlist stays: %w", err)
	}
	return nil
}

func selectWishlist(ctx context.Context, tx pgx.Tx, ownerID, wishlistID uuid.UUID) (Wishlist, error) {
	found, err := selectWishlists(ctx, tx, ownerID, wishlistID)
	if err != nil {
		return Wishlist{}, err
	}
	if len(found) == 0 {
		return Wishlist{}, ErrWishlistNotFound
	}
	return found[0], nil
}

func selectWishlists(ctx context.Context, tx pgx.Tx, ownerID, only uuid.UUID) ([]Wishlist, error) {
	var filter *uuid.UUID
	if only != uuid.Nil {
		filter = &only
	}
	rows, err := tx.Query(ctx,
		`SELECT id, name, created_at FROM app.wishlists
		 WHERE account_id = $1 AND ($2::uuid IS NULL OR id = $2)
		 ORDER BY created_at DESC, id`, ownerID, filter)
	if err != nil {
		return nil, fmt.Errorf("query wishlists: %w", err)
	}
	found, err := pgx.CollectRows(rows, func(row pgx.CollectableRow) (Wishlist, error) {
		wishlist := Wishlist{Stays: []Stay{}}
		err := row.Scan(&wishlist.ID, &wishlist.Name, &wishlist.CreatedAt)
		wishlist.CreatedAt = wishlist.CreatedAt.UTC()
		return wishlist, err
	})
	if err != nil {
		return nil, fmt.Errorf("read wishlists: %w", err)
	}
	if found == nil {
		return []Wishlist{}, nil
	}
	return found, attachStays(ctx, tx, ownerID, filter, found)
}

func attachStays(ctx context.Context, tx pgx.Tx, ownerID uuid.UUID, filter *uuid.UUID, wishlists []Wishlist) error {
	position := make(map[uuid.UUID]int, len(wishlists))
	for index, wishlist := range wishlists {
		position[wishlist.ID] = index
	}
	rows, err := tx.Query(ctx,
		`SELECT s.wishlist_id, s.listing_id, s.saved_at, `+fmt.Sprintf(availableListing, "s.listing_id")+`
		 FROM app.wishlist_stays s
		 WHERE s.account_id = $1 AND ($2::uuid IS NULL OR s.wishlist_id = $2)
		 ORDER BY s.saved_at, s.listing_id`, ownerID, filter)
	if err != nil {
		return fmt.Errorf("query wishlist stays: %w", err)
	}
	defer rows.Close()
	for rows.Next() {
		var wishlistID uuid.UUID
		var stay Stay
		if err := rows.Scan(&wishlistID, &stay.ListingID, &stay.SavedAt, &stay.Available); err != nil {
			return fmt.Errorf("scan wishlist stay: %w", err)
		}
		stay.SavedAt = stay.SavedAt.UTC()
		if index, listed := position[wishlistID]; listed {
			wishlists[index].Stays = append(wishlists[index].Stays, stay)
		}
	}
	if err := rows.Err(); err != nil {
		return fmt.Errorf("read wishlist stays: %w", err)
	}
	return nil
}
