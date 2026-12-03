package listings

import (
	"context"
	"fmt"
	"sort"

	"github.com/jackc/pgx/v5"

	"github.com/BetterGuests/BetterGuests-Server/db"
)

const (
	PlacementSearch = "search"
	PlacementMap    = "map"
	PlacementHome   = "home"
	PlacementSaved  = "saved"

	defaultFeaturedLimit = 8
	maxFeaturedLimit     = 12
	searchSponsoredLead  = 3
)

var placementMinTier = map[string]int{
	PlacementSearch: 1,
	PlacementMap:    1,
	PlacementHome:   2,
	PlacementSaved:  3,
}

func PlacementMinTier(placement string) (int, bool) {
	tier, ok := placementMinTier[placement]
	return tier, ok
}

func clampFeaturedLimit(limit int) int {
	if limit < 1 {
		return defaultFeaturedLimit
	}
	return min(limit, maxFeaturedLimit)
}

func orderByBoost(listings []PublicListing) {
	sort.SliceStable(listings, func(a, b int) bool { return listings[a].boostTier > listings[b].boostTier })
}

func promoteSponsored(listings []PublicListing, lead int) {
	sponsored := []int{}
	for index, listing := range listings {
		if listing.boostTier > 0 {
			sponsored = append(sponsored, index)
		}
	}
	sort.SliceStable(sponsored, func(a, b int) bool {
		return listings[sponsored[a]].boostTier > listings[sponsored[b]].boostTier
	})
	sponsored = sponsored[:min(lead, len(sponsored))]
	promoted := make(map[int]bool, len(sponsored))
	ordered := make([]PublicListing, 0, len(listings))
	for _, index := range sponsored {
		promoted[index] = true
		ordered = append(ordered, listings[index])
	}
	for index, listing := range listings {
		if !promoted[index] {
			ordered = append(ordered, listing)
		}
	}
	copy(listings, ordered)
}

type FeaturedReader interface {
	ListFeatured(ctx context.Context, minTier, limit int) ([]PublicListing, error)
}

func (s *PostgresListingStore) ListFeatured(ctx context.Context, minTier, limit int) ([]PublicListing, error) {
	var listings []PublicListing
	err := db.WithPublicTx(ctx, s.DB, func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx, `
			SELECT `+publicListingColumns+`
			FROM app.listings l
			WHERE l.status = 'published' AND NOT app.listing_taken_down(l.id)
			  AND app.listing_boost_tier(l.id) >= $1
			ORDER BY app.listing_boost_tier(l.id) DESC, md5(l.id::text || current_date::text), l.id
			LIMIT $2`, minTier, limit)
		if err != nil {
			return fmt.Errorf("query featured listings: %w", err)
		}
		defer rows.Close()
		for rows.Next() {
			listing, err := scanPublicListing(rows)
			if err != nil {
				return err
			}
			listings = append(listings, listing)
		}
		if err := rows.Err(); err != nil {
			return fmt.Errorf("read featured listings: %w", err)
		}
		rows.Close()
		return attachChildren(ctx, tx, listings)
	})
	if err != nil {
		return nil, err
	}
	return listings, nil
}

func (service *PublicListingService) WithFeatured(reader FeaturedReader) *PublicListingService {
	service.featured = reader
	return service
}

func (service *PublicListingService) ListFeatured(ctx context.Context, minTier, limit int) ([]PublicListing, error) {
	if service.featured == nil {
		return []PublicListing{}, nil
	}
	listings, err := service.featured.ListFeatured(ctx, minTier, clampFeaturedLimit(limit))
	if err != nil {
		return nil, err
	}
	for index := range listings {
		if err := service.prepare(ctx, &listings[index]); err != nil {
			return nil, err
		}
	}
	if listings == nil {
		listings = []PublicListing{}
	}
	return listings, nil
}
