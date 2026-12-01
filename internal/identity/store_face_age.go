package identity

import (
	"context"
	"fmt"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
)

// AdultConfirmed reports whether the account confirmed a birth date at
// least 18 years ago (the site's age gate, app.age_confirmations). Run as
// the account, so it can only see its own confirmation.
func (store *PostgresStore) AdultConfirmed(ctx context.Context, accountID uuid.UUID) (bool, error) {
	var adult bool
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM app.age_confirmations
			WHERE account_id = $1 AND date_of_birth <= current_date - interval '18 years')`, accountID).Scan(&adult)
	})
	if err != nil {
		return false, fmt.Errorf("check age: %w", err)
	}
	return adult, nil
}
