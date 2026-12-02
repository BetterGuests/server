package accounts

import (
	"context"
	"fmt"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type PostgresAccountStore struct{ DB *pgxpool.Pool }

func NewPostgresAccountStore(pool *pgxpool.Pool) *PostgresAccountStore {
	return &PostgresAccountStore{DB: pool}
}

func (store *PostgresAccountStore) Ensure(ctx context.Context, account Account) error {
	return db.WithUserTx(ctx, store.DB, account.ID.String(), func(tx pgx.Tx) error {
		inserted, err := tx.Exec(
			ctx,
			`INSERT INTO app.accounts (id, clerk_user_id) VALUES ($1, NULLIF($2, '')) ON CONFLICT DO NOTHING`,
			account.ID,
			account.ClerkUserID,
		)
		if err != nil {
			return fmt.Errorf("ensure account: %w", err)
		}
		if inserted.RowsAffected() > 0 {
			return nil
		}
		return requireExistingAccount(ctx, tx, account.ID)
	})
}

func requireExistingAccount(ctx context.Context, tx pgx.Tx, accountID uuid.UUID) error {
	var exists bool
	if err := tx.QueryRow(ctx,
		`SELECT EXISTS (SELECT 1 FROM app.accounts WHERE id = $1)`, accountID,
	).Scan(&exists); err != nil {
		return fmt.Errorf("ensure account: %w", err)
	}
	if !exists {
		return fmt.Errorf("ensure account: %w", ErrSignUpTaken)
	}
	return nil
}

func (store *PostgresAccountStore) Remember(ctx context.Context, accountID uuid.UUID, displayName, avatarURL string) error {
	return db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		if _, err := tx.Exec(
			ctx,
			`INSERT INTO app.account_names (account_id, display_name, avatar_url) VALUES ($1, $2, NULLIF($3, ''))
			 ON CONFLICT (account_id) DO UPDATE
			 SET display_name = EXCLUDED.display_name, avatar_url = EXCLUDED.avatar_url, updated_at = now()`,
			accountID,
			displayName,
			avatarURL,
		); err != nil {
			return fmt.Errorf("remember account name: %w", err)
		}
		return nil
	})
}

func (store *PostgresAccountStore) ClerkUserID(ctx context.Context, accountID uuid.UUID) (string, error) {
	var clerkUserID string
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT COALESCE(clerk_user_id, '') FROM app.accounts WHERE id = $1`, accountID,
		).Scan(&clerkUserID)
	})
	if err != nil {
		return "", fmt.Errorf("look up clerk user id: %w", err)
	}
	return clerkUserID, nil
}
