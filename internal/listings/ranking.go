package listings

import (
	"context"
	"fmt"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
)

const (
	rankingMinReviews       = 3
	rankingMinRatedListings = 20
	rankingMaxTopPercent    = 10
)

func topPercent(rated, atLeast int) int {
	if rated < rankingMinRatedListings || atLeast < 1 {
		return 0
	}
	percent := (atLeast*100 + rated - 1) / rated
	if percent > rankingMaxTopPercent {
		return 0
	}
	return percent
}

func attachRanking(ctx context.Context, tx pgx.Tx, listing *PublicListing, id uuid.UUID) error {
	var rated, atLeast int
	err := tx.QueryRow(ctx, `
		SELECT count(*), count(*) FILTER (WHERE other.rating_avg >= target.rating_avg)
		FROM app.listings target
		JOIN app.listings other
		  ON other.status = 'published' AND other.rating_count >= $2
		 AND NOT app.listing_taken_down(other.id)
		WHERE target.id = $1 AND target.rating_count >= $2`, id, rankingMinReviews).Scan(&rated, &atLeast)
	if err != nil {
		return fmt.Errorf("rank published listing: %w", err)
	}
	listing.TopPercent = topPercent(rated, atLeast)
	return nil
}
