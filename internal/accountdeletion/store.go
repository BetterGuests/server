package accountdeletion

import (
	"context"
	"errors"
	"fmt"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"
)

const restrictViolationCode = "23001"

type PostgresAccountDeletionStore struct{ DB *pgxpool.Pool }

func NewPostgresAccountDeletionStore(pool *pgxpool.Pool) *PostgresAccountDeletionStore {
	return &PostgresAccountDeletionStore{DB: pool}
}

func (store *PostgresAccountDeletionStore) asUser(ctx context.Context, accountID uuid.UUID, operation string, fn func(pgx.Tx) error) error {
	if err := db.WithUserTx(ctx, store.DB, accountID.String(), fn); err != nil {
		return fmt.Errorf("%s: %w", operation, err)
	}
	return nil
}

func (store *PostgresAccountDeletionStore) ClerkUserID(ctx context.Context, accountID uuid.UUID) (string, error) {
	var clerkUserID string
	err := store.asUser(ctx, accountID, "read sign-up", func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT COALESCE(clerk_user_id, '') FROM app.accounts WHERE id = $1`, accountID).Scan(&clerkUserID)
	})
	return clerkUserID, err
}

func (store *PostgresAccountDeletionStore) Blockers(ctx context.Context, accountID uuid.UUID) ([]Blocker, error) {
	var blockers []Blocker
	err := store.asUser(ctx, accountID, "list deletion blockers", func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx, `SELECT reason, booking_id, listing_title FROM app.account_deletion_blockers()`)
		if err != nil {
			return err
		}
		blockers, err = pgx.CollectRows(rows, func(row pgx.CollectableRow) (Blocker, error) {
			var blocker Blocker
			err := row.Scan(&blocker.Reason, &blocker.BookingID, &blocker.ListingTitle)
			return blocker, err
		})
		return err
	})
	return blockers, err
}

func (store *PostgresAccountDeletionStore) HostedStaysAhead(ctx context.Context, accountID uuid.UUID) ([]uuid.UUID, error) {
	var bookingIDs []uuid.UUID
	err := store.asUser(ctx, accountID, "list hosted stays", func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx, `SELECT booking_id FROM app.account_hosted_stays_ahead()`)
		if err != nil {
			return err
		}
		bookingIDs, err = pgx.CollectRows(rows, pgx.RowTo[uuid.UUID])
		return err
	})
	return bookingIDs, err
}

func (store *PostgresAccountDeletionStore) TripsAhead(ctx context.Context, accountID uuid.UUID) (int, error) {
	var trips int
	err := store.asUser(ctx, accountID, "count trips", func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT app.account_trips_ahead()`).Scan(&trips)
	})
	return trips, err
}

func (store *PostgresAccountDeletionStore) DeleteData(ctx context.Context, accountID uuid.UUID, emails []string) error {
	if emails == nil {
		emails = []string{}
	}
	err := store.asUser(ctx, accountID, "delete account data", func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, `SELECT app.delete_account_data($1)`, emails); err != nil {
			return err
		}
		// Progressive verification's phone and card hashes go too, except for
		// a banned account: keeping those is what stops a banned guest from
		// returning, a fraud-prevention purpose privacy laws allow.
		if _, err := tx.Exec(ctx, `DELETE FROM app.account_identifiers WHERE account_id = $1 AND NOT app.is_banned($1)`, accountID); err != nil {
			return err
		}
		// Apps the guest connected (ChatGPT, Claude) lose access and their records go.
		if _, err := tx.Exec(ctx, `DELETE FROM app.oauth_tokens WHERE account_id = $1`, accountID); err != nil {
			return err
		}
		_, err := tx.Exec(ctx, `DELETE FROM app.oauth_codes WHERE account_id = $1`, accountID)
		return err
	})
	var pgError *pgconn.PgError
	if errors.As(err, &pgError) && pgError.Code == restrictViolationCode {
		return ErrBlocked
	}
	return err
}

func (store *PostgresAccountDeletionStore) RemoveFinishedStayData(ctx context.Context) error {
	if _, err := store.DB.Exec(ctx, `SELECT app.remove_finished_stay_data()`); err != nil {
		return fmt.Errorf("remove finished stay data: %w", err)
	}
	return nil
}

func (store *PostgresAccountDeletionStore) Closures(ctx context.Context, limit int) ([]Closure, error) {
	rows, err := store.DB.Query(ctx,
		`SELECT account_id, clerk_user_id FROM app.account_signins_to_remove($1)`, limit)
	if err != nil {
		return nil, fmt.Errorf("list sign-ins to remove: %w", err)
	}
	return pgx.CollectRows(rows, func(row pgx.CollectableRow) (Closure, error) {
		var closure Closure
		err := row.Scan(&closure.AccountID, &closure.ClerkUserID)
		return closure, err
	})
}

func (store *PostgresAccountDeletionStore) MarkSignInRemoved(ctx context.Context, accountID uuid.UUID) error {
	if _, err := store.DB.Exec(ctx, `SELECT app.mark_account_signin_removed($1)`, accountID); err != nil {
		return fmt.Errorf("mark sign-in removed: %w", err)
	}
	return nil
}

func (store *PostgresAccountDeletionStore) IsDeleted(ctx context.Context, accountID uuid.UUID) (bool, error) {
	var deleted bool
	if err := store.DB.QueryRow(ctx, `SELECT app.account_is_deleted($1)`, accountID).Scan(&deleted); err != nil {
		return false, fmt.Errorf("check account deletion: %w", err)
	}
	return deleted, nil
}
