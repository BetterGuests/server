package pms

import (
	"context"
	"fmt"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type ConnectionRecorder interface {
	Record(ctx context.Context, hostID uuid.UUID, provider ProviderName) error
}

type PostgresConnectionStore struct{ DB *pgxpool.Pool }

func NewPostgresConnectionStore(pool *pgxpool.Pool) *PostgresConnectionStore {
	return &PostgresConnectionStore{DB: pool}
}

func (store *PostgresConnectionStore) Record(ctx context.Context, hostID uuid.UUID, provider ProviderName) error {
	return db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, `INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING`, hostID); err != nil {
			return fmt.Errorf("ensure host account: %w", err)
		}
		_, err := tx.Exec(ctx, `
			INSERT INTO app.host_pms_connections (host_id, provider) VALUES ($1, $2)
			ON CONFLICT (host_id, provider) DO NOTHING`, hostID, string(provider))
		if err != nil {
			return fmt.Errorf("record property system connection: %w", err)
		}
		return nil
	})
}

func (store *PostgresConnectionStore) Connected(ctx context.Context, hostID uuid.UUID) (bool, error) {
	var connected bool
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM app.host_pms_connections WHERE host_id = $1)`, hostID).Scan(&connected)
	})
	if err != nil {
		return false, fmt.Errorf("check property system connection: %w", err)
	}
	return connected, nil
}
