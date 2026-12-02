package destinations

import (
	"context"
	_ "embed"
	"encoding/json"
	"fmt"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

//go:embed catalog.json
var catalogJSON []byte

// EmbeddedCatalog is the reviewed list of regions, parks and other places that a
// geocoder answers badly. Add a place by adding an entry to catalog.json with its
// OpenStreetMap boundary; no code changes.
type EmbeddedCatalog struct{ entries []CatalogEntry }

func NewEmbeddedCatalog() (*EmbeddedCatalog, error) {
	var entries []CatalogEntry
	if err := json.Unmarshal(catalogJSON, &entries); err != nil {
		return nil, fmt.Errorf("read destination catalog: %w", err)
	}
	for _, entry := range entries {
		if entry.ID == "" || len(entry.Aliases) == 0 || !entry.Bounds.valid() {
			return nil, fmt.Errorf("read destination catalog: entry %q is incomplete", entry.ID)
		}
	}
	return &EmbeddedCatalog{entries: entries}, nil
}

func (catalog *EmbeddedCatalog) Entries() []CatalogEntry {
	return catalog.entries
}

type PostgresDestinationStore struct{ DB *pgxpool.Pool }

func NewPostgresDestinationStore(pool *pgxpool.Pool) *PostgresDestinationStore {
	return &PostgresDestinationStore{DB: pool}
}

// ListingPlaces returns each town with published listings, with the middle of
// its listings and how many there are. The middle is rounded like public listing
// coordinates: a town with one home must not give away where that home is.
func (store *PostgresDestinationStore) ListingPlaces(ctx context.Context) ([]ListingPlace, error) {
	places := []ListingPlace{}
	err := db.WithPublicTx(ctx, store.DB, func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx, `
			SELECT l.city, coalesce(l.region, ''),
			       round(avg(l.latitude)::numeric, 2)::float8, round(avg(l.longitude)::numeric, 2)::float8, count(*)
			FROM app.listings l
			WHERE l.status = 'published' AND NOT app.listing_taken_down(l.id) AND l.city <> ''
			GROUP BY l.city, l.region
			ORDER BY count(*) DESC, l.city`)
		if err != nil {
			return fmt.Errorf("query listing places: %w", err)
		}
		defer rows.Close()
		for rows.Next() {
			var place ListingPlace
			if err := rows.Scan(&place.City, &place.Region, &place.Center.Latitude, &place.Center.Longitude, &place.Listings); err != nil {
				return fmt.Errorf("scan listing place: %w", err)
			}
			places = append(places, place)
		}
		return rows.Err()
	})
	if err != nil {
		return nil, err
	}
	return places, nil
}
