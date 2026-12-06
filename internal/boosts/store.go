package boosts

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

const uniqueViolationCode = "23505"

type PostgresStore struct{ DB *pgxpool.Pool }

func NewPostgresStore(pool *pgxpool.Pool) *PostgresStore { return &PostgresStore{DB: pool} }

const boostColumns = `id, listing_id, host_id, tier, price_cents, currency, status, auto_renew,
	starts_at, ends_at, periods_paid, coalesce(payment_intent_id, '')`

func scanBoost(row pgx.Row) (Boost, error) {
	var boost Boost
	err := row.Scan(&boost.ID, &boost.ListingID, &boost.HostID, &boost.TierLevel, &boost.PriceCents, &boost.Currency,
		&boost.Status, &boost.AutoRenew, &boost.StartsAt, &boost.EndsAt, &boost.PeriodsPaid, &boost.PaymentIntentID)
	if err != nil {
		return Boost{}, err
	}
	if tier, ok := TierByLevel(boost.TierLevel); ok {
		boost.Tier = tier.Key
	}
	return boost, nil
}

func (store *PostgresStore) Listing(ctx context.Context, hostID, listingID uuid.UUID) (ListingState, error) {
	var state ListingState
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `
			SELECT host_id, status = 'published' AND archived_at IS NULL AND NOT app.listing_taken_down(id)
			FROM app.listings WHERE id = $1`, listingID).Scan(&state.HostID, &state.Published)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return ListingState{}, ErrListingMissing
	}
	if err != nil {
		return ListingState{}, fmt.Errorf("select boost listing: %w", err)
	}
	return state, nil
}

func (store *PostgresStore) Create(ctx context.Context, boost Boost) error {
	err := db.WithUserTx(ctx, store.DB, boost.HostID.String(), func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `
			INSERT INTO app.listing_boosts
			  (id, listing_id, host_id, tier, price_cents, currency, status, auto_renew, starts_at, ends_at, payment_intent_id, periods_paid)
			VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)`,
			boost.ID, boost.ListingID, boost.HostID, boost.TierLevel, boost.PriceCents, boost.Currency, boost.Status,
			boost.AutoRenew, boost.StartsAt, boost.EndsAt, boost.PaymentIntentID, boost.PeriodsPaid)
		return err
	})
	var pgErr *pgconn.PgError
	if errors.As(err, &pgErr) && pgErr.Code == uniqueViolationCode {
		return ErrAlreadyBoosted
	}
	if err != nil {
		return fmt.Errorf("insert listing boost: %w", err)
	}
	return nil
}

func (store *PostgresStore) ActiveForHost(ctx context.Context, hostID uuid.UUID, now time.Time) ([]Boost, error) {
	var found []Boost
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx, `
			SELECT `+boostColumns+` FROM app.listing_boosts
			WHERE host_id = $1 AND status = 'active' AND ends_at > $2
			ORDER BY ends_at`, hostID, now)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			boost, err := scanBoost(rows)
			if err != nil {
				return err
			}
			found = append(found, boost)
		}
		return rows.Err()
	})
	if err != nil {
		return nil, fmt.Errorf("select host boosts: %w", err)
	}
	return found, nil
}

func (store *PostgresStore) Get(ctx context.Context, hostID, boostID uuid.UUID) (Boost, bool, error) {
	var boost Boost
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		var err error
		boost, err = scanBoost(tx.QueryRow(ctx, `SELECT `+boostColumns+` FROM app.listing_boosts WHERE id = $1`, boostID))
		return err
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return Boost{}, false, nil
	}
	if err != nil {
		return Boost{}, false, fmt.Errorf("select boost: %w", err)
	}
	return boost, true, nil
}

func (store *PostgresStore) SetAutoRenew(ctx context.Context, hostID, listingID uuid.UUID, autoRenew bool, now time.Time) (Boost, error) {
	var boost Boost
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		var err error
		boost, err = scanBoost(tx.QueryRow(ctx, `
			UPDATE app.listing_boosts SET auto_renew = $3, updated_at = now()
			WHERE listing_id = $1 AND host_id = $2 AND status = 'active' AND ends_at > $4
			RETURNING `+boostColumns, listingID, hostID, autoRenew, now))
		return err
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return Boost{}, ErrNoBoost
	}
	if err != nil {
		return Boost{}, fmt.Errorf("update boost renewal: %w", err)
	}
	return boost, nil
}

func (store *PostgresStore) Extend(ctx context.Context, boost Boost, endsAt time.Time, paymentIntentID string) error {
	return db.WithUserTx(ctx, store.DB, boost.HostID.String(), func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `
			UPDATE app.listing_boosts
			SET ends_at = $2, payment_intent_id = $3, periods_paid = periods_paid + 1, updated_at = now()
			WHERE id = $1 AND status = 'active' AND periods_paid = $4`, boost.ID, endsAt, paymentIntentID, boost.PeriodsPaid)
		if err != nil {
			return fmt.Errorf("extend boost: %w", err)
		}
		return nil
	})
}

func (store *PostgresStore) End(ctx context.Context, boost Boost) error {
	return db.WithUserTx(ctx, store.DB, boost.HostID.String(), func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `
			UPDATE app.listing_boosts SET status = 'ended', updated_at = now()
			WHERE id = $1 AND status = 'active' AND periods_paid = $2`, boost.ID, boost.PeriodsPaid)
		if err != nil {
			return fmt.Errorf("end boost: %w", err)
		}
		return nil
	})
}

func (store *PostgresStore) Due(ctx context.Context, limit int) ([]DueBoost, error) {
	var due []DueBoost
	err := db.WithPublicTx(ctx, store.DB, func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx, `SELECT boost_id, host_id FROM app.due_listing_boosts($1)`, limit)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var item DueBoost
			if err := rows.Scan(&item.ID, &item.HostID); err != nil {
				return err
			}
			due = append(due, item)
		}
		return rows.Err()
	})
	if err != nil {
		return nil, fmt.Errorf("select due boosts: %w", err)
	}
	return due, nil
}
