package guesttier

import (
	"context"
	"fmt"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type PostgresGuestTierStore struct{ DB *pgxpool.Pool }

func NewPostgresGuestTierStore(pool *pgxpool.Pool) *PostgresGuestTierStore {
	return &PostgresGuestTierStore{DB: pool}
}

func (store *PostgresGuestTierStore) Facts(ctx context.Context, guestID uuid.UUID) (Facts, error) {
	var facts Facts
	err := db.WithUserTx(ctx, store.DB, guestID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `
			SELECT banned, completed_stays, review_count, average_rating, recent_cancellations
			FROM app.guest_tier_facts($1)`, guestID,
		).Scan(&facts.Banned, &facts.CompletedStays, &facts.ReviewCount, &facts.AverageRating, &facts.RecentCancellations)
	})
	if err != nil {
		return Facts{}, fmt.Errorf("select guest tier facts: %w", err)
	}
	return facts, nil
}
