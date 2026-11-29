package timezones

import (
	"context"
	"fmt"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type PostgresTimeZoneStore struct{ DB *pgxpool.Pool }

func NewPostgresTimeZoneStore(pool *pgxpool.Pool) *PostgresTimeZoneStore {
	return &PostgresTimeZoneStore{DB: pool}
}

func (store *PostgresTimeZoneStore) ListingsOnZone(ctx context.Context, zone string) ([]ListingZone, error) {
	if err := store.requireDatabaseAdmin(ctx); err != nil {
		return nil, err
	}
	rows, err := store.DB.Query(ctx,
		`SELECT l.id, l.city, COALESCE(l.region, '') AS region, l.latitude, l.longitude,
		        EXISTS (SELECT 1 FROM app.listing_arrival_guides g WHERE g.listing_id = l.id) AS has_arrival_guide,
		        (SELECT count(*) FROM app.bookings b
		          WHERE b.listing_id = l.id AND b.status IN ('requested', 'pending', 'confirmed')
		            AND b.ends_on >= current_date) AS open_bookings
		 FROM app.listings l
		 WHERE l.time_zone = $1
		 ORDER BY l.created_at, l.id`,
		zone,
	)
	if err != nil {
		return nil, fmt.Errorf("query listings: %w", err)
	}
	listings, err := pgx.CollectRows(rows, pgx.RowToStructByPos[ListingZone])
	if err != nil {
		return nil, fmt.Errorf("read listings: %w", err)
	}
	return listings, nil
}

func (store *PostgresTimeZoneStore) MoveListings(ctx context.Context, from string, moves []Move) ([]uuid.UUID, error) {
	if err := store.requireDatabaseAdmin(ctx); err != nil {
		return nil, err
	}
	ids := make([]uuid.UUID, len(moves))
	zones := make([]string, len(moves))
	for index, move := range moves {
		ids[index], zones[index] = move.ID, move.Zone
	}
	rows, err := store.DB.Query(ctx,
		`UPDATE app.listings AS l SET time_zone = moved.zone, updated_at = now()
		 FROM unnest($1::uuid[], $2::text[]) AS moved(id, zone)
		 WHERE l.id = moved.id AND l.time_zone = $3
		   AND NOT EXISTS (SELECT 1 FROM app.listing_arrival_guides g WHERE g.listing_id = l.id)
		 RETURNING l.id`,
		ids, zones, from,
	)
	if err != nil {
		return nil, fmt.Errorf("update listing time zones: %w", err)
	}
	changed, err := pgx.CollectRows(rows, pgx.RowTo[uuid.UUID])
	if err != nil {
		return nil, fmt.Errorf("read updated listings: %w", err)
	}
	return changed, nil
}

func (store *PostgresTimeZoneStore) requireDatabaseAdmin(ctx context.Context) error {
	var bypasses bool
	if err := store.DB.QueryRow(ctx,
		`SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = current_user`,
	).Scan(&bypasses); err != nil {
		return fmt.Errorf("check database role: %w", err)
	}
	if !bypasses {
		return ErrNotDatabaseAdmin
	}
	return nil
}
