package pricing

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

type PostgresPricingStore struct{ DB *pgxpool.Pool }

func NewPostgresPricingStore(pool *pgxpool.Pool) *PostgresPricingStore {
	return &PostgresPricingStore{DB: pool}
}

func (store *PostgresPricingStore) Quote(ctx context.Context, listingID uuid.UUID, stay Dates) (Quote, error) {
	quote := Quote{Nights: []Night{}}
	err := db.WithPublicTx(ctx, store.DB, func(tx pgx.Tx) error {
		err := tx.QueryRow(ctx, `
			SELECT l.refundable_cleaning_fee_cents, l.currency,
			       COALESCE((SELECT r.minimum_nights FROM app.listing_night_rates r WHERE r.listing_id = l.id AND r.night = $2), l.minimum_nights)
			FROM app.listings l
			WHERE l.id = $1 AND l.status = 'published' AND NOT app.listing_taken_down(l.id)`,
			listingID, stay.From,
		).Scan(&quote.CleaningFeeCents, &quote.Currency, &quote.MinimumNights)
		if errors.Is(err, pgx.ErrNoRows) {
			return ErrListingNotFound
		}
		if err != nil {
			return fmt.Errorf("look up listing: %w", err)
		}
		rows, err := tx.Query(ctx, `SELECT night, price_cents FROM app.stay_night_prices($1, $2, $3)`, listingID, stay.From, stay.To)
		if err != nil {
			return fmt.Errorf("query night prices: %w", err)
		}
		defer rows.Close()
		for rows.Next() {
			var night time.Time
			var price *int
			if err := rows.Scan(&night, &price); err != nil {
				return fmt.Errorf("scan night price: %w", err)
			}
			if price == nil {
				return ErrUnpriced
			}
			quote.Nights = append(quote.Nights, Night{Date: night.Format(time.DateOnly), PriceCents: *price})
			quote.StayCents += *price
		}
		return rows.Err()
	})
	if err != nil {
		return Quote{}, err
	}
	quote.TotalCents = quote.StayCents + quote.CleaningFeeCents
	return quote, nil
}

func (store *PostgresPricingStore) TimeZone(ctx context.Context, hostID, listingID uuid.UUID) (string, error) {
	var timeZone string
	err := store.asOwner(ctx, hostID, listingID, func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT time_zone FROM app.listings WHERE id = $1`, listingID).Scan(&timeZone)
	})
	return timeZone, err
}

func (store *PostgresPricingStore) Rates(ctx context.Context, hostID, listingID uuid.UUID, dates Dates) (Rates, error) {
	found := Rates{Rates: []Rate{}}
	err := store.asOwner(ctx, hostID, listingID, func(tx pgx.Tx) error {
		if err := tx.QueryRow(ctx,
			`SELECT COALESCE(nightly_price_cents, 0), minimum_nights FROM app.listings WHERE id = $1`, listingID,
		).Scan(&found.BasePriceCents, &found.MinimumNights); err != nil {
			return fmt.Errorf("read base price: %w", err)
		}
		rows, err := tx.Query(ctx, `
			SELECT night, price_cents, minimum_nights FROM app.listing_night_rates
			WHERE listing_id = $1 AND night >= $2 AND night < $3 ORDER BY night`,
			listingID, dates.From, dates.To)
		if err != nil {
			return fmt.Errorf("query night rates: %w", err)
		}
		defer rows.Close()
		for rows.Next() {
			var night time.Time
			var rate Rate
			if err := rows.Scan(&night, &rate.PriceCents, &rate.MinimumNights); err != nil {
				return fmt.Errorf("scan night rate: %w", err)
			}
			rate.Date = night.Format(time.DateOnly)
			found.Rates = append(found.Rates, rate)
		}
		return rows.Err()
	})
	if err != nil {
		return Rates{}, err
	}
	return found, nil
}

func (store *PostgresPricingStore) SetRates(ctx context.Context, hostID, listingID uuid.UUID, change Change) error {
	return store.asOwner(ctx, hostID, listingID, func(tx pgx.Tx) error {
		if change.PriceCents == nil && change.MinimumNights == nil {
			_, err := tx.Exec(ctx,
				`DELETE FROM app.listing_night_rates WHERE listing_id = $1 AND night >= $2 AND night < $3`,
				listingID, change.From, change.To)
			if err != nil {
				return fmt.Errorf("clear night rates: %w", err)
			}
			return nil
		}
		_, err := tx.Exec(ctx, `
			INSERT INTO app.listing_night_rates (listing_id, night, price_cents, minimum_nights)
			SELECT $1, $2::date + step, $4, $5 FROM generate_series(0, $3::date - $2::date - 1) AS step
			ON CONFLICT (listing_id, night) DO UPDATE
			SET price_cents = EXCLUDED.price_cents, minimum_nights = EXCLUDED.minimum_nights`,
			listingID, change.From, change.To, change.PriceCents, change.MinimumNights)
		if err != nil {
			return fmt.Errorf("save night rates: %w", err)
		}
		return nil
	})
}

func (store *PostgresPricingStore) asOwner(ctx context.Context, hostID, listingID uuid.UUID, work func(pgx.Tx) error) error {
	return db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		var owner uuid.UUID
		err := tx.QueryRow(ctx, `SELECT host_id FROM app.listings WHERE id = $1`, listingID).Scan(&owner)
		if errors.Is(err, pgx.ErrNoRows) {
			return ErrListingNotFound
		}
		if err != nil {
			return fmt.Errorf("find listing: %w", err)
		}
		if owner != hostID {
			return ErrNotListingOwner
		}
		return work(tx)
	})
}
