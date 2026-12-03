package hostdiscounts

import (
	"context"
	"errors"
	"fmt"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/BetterGuests/BetterGuests-Server/internal/guesttier"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type PostgresHostDiscountStore struct{ DB *pgxpool.Pool }

func NewPostgresHostDiscountStore(pool *pgxpool.Pool) *PostgresHostDiscountStore {
	return &PostgresHostDiscountStore{DB: pool}
}

func (store *PostgresHostDiscountStore) Percents(ctx context.Context, actingUserID, hostID uuid.UUID) (map[guesttier.Tier]int, error) {
	percents := map[guesttier.Tier]int{}
	err := db.WithUserTx(ctx, store.DB, actingUserID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx, `SELECT tier, percent FROM app.host_discount_percents($1)`, hostID)
		if err != nil {
			return fmt.Errorf("query discount tiers: %w", err)
		}
		defer rows.Close()
		for rows.Next() {
			var tier string
			var percent int
			if err := rows.Scan(&tier, &percent); err != nil {
				return fmt.Errorf("scan discount tier: %w", err)
			}
			percents[guesttier.Tier(tier)] = percent
		}
		return rows.Err()
	})
	if err != nil {
		return nil, err
	}
	return percents, nil
}

func (store *PostgresHostDiscountStore) Replace(ctx context.Context, hostID uuid.UUID, percents map[guesttier.Tier]int) error {
	return db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, `INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING`, hostID); err != nil {
			return fmt.Errorf("ensure host account: %w", err)
		}
		for tier, percent := range percents {
			if _, err := tx.Exec(ctx, `
				INSERT INTO app.host_discount_tiers (host_id, tier, percent) VALUES ($1, $2, $3)
				ON CONFLICT (host_id, tier) DO UPDATE SET percent = EXCLUDED.percent`,
				hostID, string(tier), percent); err != nil {
				return fmt.Errorf("save discount tier: %w", err)
			}
		}
		return nil
	})
}

func (store *PostgresHostDiscountStore) ListingHost(ctx context.Context, actingUserID, listingID uuid.UUID) (uuid.UUID, bool, error) {
	var hostID uuid.UUID
	err := db.WithUserTx(ctx, store.DB, actingUserID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT host_id FROM app.listings WHERE id = $1`, listingID).Scan(&hostID)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return uuid.Nil, false, nil
	}
	if err != nil {
		return uuid.Nil, false, fmt.Errorf("find listing host: %w", err)
	}
	return hostID, true, nil
}

func (store *PostgresHostDiscountStore) PublishedHosts(ctx context.Context, actingUserID uuid.UUID) (map[uuid.UUID]uuid.UUID, error) {
	hosts := map[uuid.UUID]uuid.UUID{}
	err := db.WithUserTx(ctx, store.DB, actingUserID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx, `
			SELECT l.id, l.host_id
			FROM app.listings l
			WHERE l.status = 'published' AND NOT app.listing_taken_down(l.id)`)
		if err != nil {
			return fmt.Errorf("query published listing hosts: %w", err)
		}
		defer rows.Close()
		for rows.Next() {
			var listingID, hostID uuid.UUID
			if err := rows.Scan(&listingID, &hostID); err != nil {
				return fmt.Errorf("scan published listing host: %w", err)
			}
			hosts[listingID] = hostID
		}
		return rows.Err()
	})
	if err != nil {
		return nil, err
	}
	return hosts, nil
}
