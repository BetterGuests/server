package verification

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

const passedVerification = `status = 'completed' AND revoked_at IS NULL AND (review_state IS NULL OR review_state = 'cleared')`

type PostgresVerificationStore struct{ DB *pgxpool.Pool }

func NewPostgresVerificationStore(pool *pgxpool.Pool) *PostgresVerificationStore {
	return &PostgresVerificationStore{DB: pool}
}

func (store *PostgresVerificationStore) HasCompleted(ctx context.Context, accountID uuid.UUID) (bool, error) {
	var completed bool
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM app.identity_verifications WHERE account_id = $1 AND `+passedVerification+`)`, accountID).Scan(&completed)
	})
	if err != nil {
		return false, fmt.Errorf("check completed verification: %w", err)
	}
	return completed, nil
}

func (store *PostgresVerificationStore) LatestCompleted(ctx context.Context, accountID uuid.UUID) (CompletedVerification, bool, error) {
	var completed CompletedVerification
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT id, COALESCE(last_event_at, updated_at) FROM app.identity_verifications
			 WHERE account_id = $1 AND `+passedVerification+`
			 ORDER BY COALESCE(last_event_at, updated_at) DESC
			 LIMIT 1`,
			accountID).Scan(&completed.ID, &completed.CompletedAt)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return CompletedVerification{}, false, nil
	}
	if err != nil {
		return CompletedVerification{}, false, fmt.Errorf("latest completed verification: %w", err)
	}
	return completed, true, nil
}

func (store *PostgresVerificationStore) Attempts(ctx context.Context, accountID uuid.UUID) ([]Attempt, error) {
	var attempts []Attempt
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx,
			`SELECT status, COALESCE(review_state, ''), revoked_at IS NOT NULL,
			        COALESCE(last_event_at, updated_at)
			 FROM app.identity_verifications
			 WHERE account_id = $1
			 ORDER BY created_at DESC, id`,
			accountID)
		if err != nil {
			return err
		}
		attempts, err = pgx.CollectRows(rows, func(row pgx.CollectableRow) (Attempt, error) {
			var attempt Attempt
			err := row.Scan(&attempt.Status, &attempt.Review, &attempt.Revoked, &attempt.CompletedAt)
			return attempt, err
		})
		return err
	})
	if err != nil {
		return nil, fmt.Errorf("list verification attempts: %w", err)
	}
	return attempts, nil
}

func (store *PostgresVerificationStore) RecordPass(ctx context.Context, accountID uuid.UUID, reference string, at time.Time) error {
	return db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, `INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING`, accountID); err != nil {
			return fmt.Errorf("ensure account: %w", err)
		}
		id := uuid.New()
		if _, err := tx.Exec(ctx, `INSERT INTO app.identity_verifications (id, account_id, persona_inquiry_id, status, created_at, updated_at) VALUES ($1,$2,$3,$4,$5,$5)`,
			id, accountID, reference, string(StatusCreated), at); err != nil {
			return fmt.Errorf("insert verification: %w", err)
		}
		if _, err := tx.Exec(ctx, `UPDATE app.identity_verifications SET status = $2, last_event_at = $3, updated_at = now() WHERE id = $1`,
			id, string(StatusCompleted), at); err != nil {
			return fmt.Errorf("record passed verification: %w", err)
		}
		return nil
	})
}

func (store *PostgresVerificationStore) ListDueForRedaction(ctx context.Context, retentionDays, holdCapDays, batchSize int) ([]DueVerification, error) {
	rows, err := store.DB.Query(ctx,
		`SELECT id, account_id FROM app.identity_verifications_due_for_redaction($1, $2, $3)`,
		retentionDays, holdCapDays, batchSize)
	if err != nil {
		return nil, fmt.Errorf("list verifications due for redaction: %w", err)
	}
	defer rows.Close()
	var due []DueVerification
	for rows.Next() {
		var item DueVerification
		if err := rows.Scan(&item.ID, &item.AccountID); err != nil {
			return nil, fmt.Errorf("scan verification due for redaction: %w", err)
		}
		due = append(due, item)
	}
	if err := rows.Err(); err != nil {
		return nil, fmt.Errorf("read verifications due for redaction: %w", err)
	}
	return due, nil
}

func (store *PostgresVerificationStore) MarkRedacted(ctx context.Context, id uuid.UUID) error {
	if _, err := store.DB.Exec(ctx, `SELECT app.mark_identity_verification_redacted($1)`, id); err != nil {
		return fmt.Errorf("mark verification redacted: %w", err)
	}
	return nil
}

func (store *PostgresVerificationStore) ApplyVerificationPauses(ctx context.Context, validDays, graceDays int) error {
	if _, err := store.DB.Exec(ctx, `SELECT app.apply_verification_pauses($1, $2)`, validDays, graceDays); err != nil {
		return fmt.Errorf("apply verification pauses: %w", err)
	}
	return nil
}

func (store *PostgresVerificationStore) RequestDeletion(ctx context.Context, accountID uuid.UUID) ([]RequestedDeletion, error) {
	var requested []RequestedDeletion
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx, `SELECT id, held FROM app.request_identity_data_deletion()`)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var item RequestedDeletion
			if err := rows.Scan(&item.ID, &item.Held); err != nil {
				return err
			}
			requested = append(requested, item)
		}
		return rows.Err()
	})
	if err != nil {
		return nil, fmt.Errorf("request ID deletion: %w", err)
	}
	return requested, nil
}
