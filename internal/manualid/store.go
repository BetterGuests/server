package manualid

import (
	"context"
	"fmt"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

const openLimit = 200

type PostgresStore struct{ DB *pgxpool.Pool }

func NewPostgresStore(pool *pgxpool.Pool) *PostgresStore { return &PostgresStore{DB: pool} }

func (store *PostgresStore) Request(ctx context.Context, accountID uuid.UUID, issuer string, at time.Time) error {
	return db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, `INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING`, accountID); err != nil {
			return fmt.Errorf("ensure account: %w", err)
		}
		_, err := tx.Exec(ctx,
			`INSERT INTO app.manual_id_checks (account_id, issuer, requested_at) VALUES ($1, $2, $3)
			 ON CONFLICT (account_id) DO NOTHING`, accountID, issuer, at)
		return err
	})
}

func (store *PostgresStore) Open(ctx context.Context, adminID uuid.UUID) ([]Request, error) {
	open := []Request{}
	err := db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx,
			`SELECT m.account_id, COALESCE(n.display_name, ''), m.issuer, m.requested_at
			 FROM app.manual_id_checks m
			 LEFT JOIN app.account_names n ON n.account_id = m.account_id
			 WHERE m.verified_at IS NULL
			 ORDER BY m.requested_at, m.account_id
			 LIMIT $1`, openLimit)
		if err != nil {
			return err
		}
		open, err = pgx.CollectRows(rows, func(row pgx.CollectableRow) (Request, error) {
			var request Request
			err := row.Scan(&request.AccountID, &request.Name, &request.Issuer, &request.RequestedAt)
			return request, err
		})
		return err
	})
	if err != nil {
		return nil, err
	}
	return open, nil
}

func (store *PostgresStore) MarkVerified(ctx context.Context, adminID, accountID uuid.UUID, at time.Time) error {
	return db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		tag, err := tx.Exec(ctx,
			`UPDATE app.manual_id_checks SET verified_by = $2, verified_at = $3
			 WHERE account_id = $1 AND verified_at IS NULL`, accountID, adminID, at)
		if err != nil {
			return err
		}
		if tag.RowsAffected() == 0 {
			return ErrNotFound
		}
		return nil
	})
}
