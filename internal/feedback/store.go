package feedback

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

const ensureAccount = `INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING`

type PostgresFeedbackStore struct {
	DB *pgxpool.Pool
}

func NewPostgresFeedbackStore(pool *pgxpool.Pool) *PostgresFeedbackStore {
	return &PostgresFeedbackStore{DB: pool}
}

func (store *PostgresFeedbackStore) Create(ctx context.Context, entry Entry) error {
	return db.WithUserTx(ctx, store.DB, entry.SenderID.String(), func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, ensureAccount, entry.SenderID); err != nil {
			return fmt.Errorf("ensure account: %w", err)
		}
		var screenshot []byte
		if entry.ScreenshotType != "" {
			screenshot = entry.Submission.Screenshot
		}
		_, err := tx.Exec(ctx,
			`INSERT INTO app.feedback
			   (id, account_id, sender_name, kind, step, message, platform, page, screenshot, screenshot_type, created_at)
			 VALUES ($1, $2,
			   left(COALESCE((SELECT NULLIF(n.display_name, '') FROM app.account_names n WHERE n.account_id = $2), 'Member'), 200),
			   $3, $4, $5, $6, $7, $8, NULLIF($9, ''), $10)`,
			entry.ID, entry.SenderID, entry.Submission.Kind, entry.Submission.Step, entry.Submission.Message,
			entry.Submission.Platform, entry.Submission.Page, screenshot, entry.ScreenshotType, entry.CreatedAt)
		if err != nil {
			return fmt.Errorf("insert feedback: %w", err)
		}
		return nil
	})
}

func (store *PostgresFeedbackStore) List(ctx context.Context, adminID uuid.UUID, open bool, limit int) ([]Item, error) {
	items := []Item{}
	err := db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx,
			`SELECT id, sender_name, kind, step, message, platform, page, screenshot IS NOT NULL,
			        created_at, resolved_at
			 FROM app.feedback
			 WHERE (resolved_at IS NULL) = $1
			 ORDER BY resolved_at DESC, created_at DESC, id
			 LIMIT $2`, open, limit)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var item Item
			if err := rows.Scan(
				&item.ID, &item.SenderName, &item.Kind, &item.Step, &item.Message, &item.Platform,
				&item.Page, &item.HasScreenshot, &item.CreatedAt, &item.ResolvedAt,
			); err != nil {
				return err
			}
			items = append(items, item)
		}
		return rows.Err()
	})
	if err != nil {
		return nil, fmt.Errorf("select feedback: %w", err)
	}
	return items, nil
}

func (store *PostgresFeedbackStore) Screenshot(ctx context.Context, adminID, feedbackID uuid.UUID) (Screenshot, error) {
	var screenshot Screenshot
	err := db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT screenshot_type, screenshot FROM app.feedback WHERE id = $1 AND screenshot IS NOT NULL`,
			feedbackID).Scan(&screenshot.ContentType, &screenshot.Data)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return Screenshot{}, ErrFeedbackNotFound
	}
	if err != nil {
		return Screenshot{}, fmt.Errorf("select screenshot: %w", err)
	}
	return screenshot, nil
}

func (store *PostgresFeedbackStore) Resolve(ctx context.Context, adminID, feedbackID uuid.UUID, at time.Time) error {
	return db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, ensureAccount, adminID); err != nil {
			return fmt.Errorf("ensure account: %w", err)
		}
		tag, err := tx.Exec(ctx,
			`UPDATE app.feedback SET resolved_by = $2, resolved_at = $3 WHERE id = $1 AND resolved_at IS NULL`,
			feedbackID, adminID, at)
		if err != nil {
			return fmt.Errorf("update feedback: %w", err)
		}
		if tag.RowsAffected() == 0 {
			return ErrFeedbackNotFound
		}
		return nil
	})
}
