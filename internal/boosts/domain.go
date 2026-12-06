package boosts

import (
	"context"
	"errors"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/hostbilling"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/google/uuid"
)

var (
	ErrUnknownTier    = errors.New("pick Spotlight, Featured or Premier")
	ErrListingMissing = errors.New("listing not found")
	ErrNotOwner       = errors.New("you can only boost your own listing")
	ErrNotPublished   = errors.New("publish the listing before boosting it")
	ErrAlreadyBoosted = errors.New("this listing is already boosted")
	ErrNoBoost        = errors.New("this listing has no active boost")
	ErrNoCard         = errors.New("add a card to boost a listing")
	ErrOnHold         = errors.New("fix your failed payment before boosting")
)

const (
	Period       = 30 * 24 * time.Hour
	Currency     = "usd"
	StatusActive = "active"
	StatusEnded  = "ended"
)

type Tier struct {
	Level      int      `json:"level"`
	Key        string   `json:"key"`
	Name       string   `json:"name"`
	PriceCents int      `json:"price_cents"`
	Placements []string `json:"placements"`
}

func catalog() []Tier {
	return []Tier{
		{Level: 1, Key: "spotlight", Name: "Spotlight", PriceCents: 2495},
		{Level: 2, Key: "featured", Name: "Featured", PriceCents: 4995},
		{Level: 3, Key: "premier", Name: "Premier", PriceCents: 9995},
	}
}

var placementOrder = []string{listings.PlacementSearch, listings.PlacementMap, listings.PlacementHome, listings.PlacementSaved}

func Tiers() []Tier {
	tiers := catalog()
	for index := range tiers {
		tiers[index].Placements = placementsFor(tiers[index].Level)
	}
	return tiers
}

func placementsFor(level int) []string {
	placements := []string{}
	for _, placement := range placementOrder {
		if minimum, _ := listings.PlacementMinTier(placement); level >= minimum {
			placements = append(placements, placement)
		}
	}
	return placements
}

func TierByKey(key string) (Tier, bool) {
	for _, tier := range Tiers() {
		if tier.Key == key {
			return tier, true
		}
	}
	return Tier{}, false
}

func TierByLevel(level int) (Tier, bool) {
	for _, tier := range Tiers() {
		if tier.Level == level {
			return tier, true
		}
	}
	return Tier{}, false
}

type Boost struct {
	ID              uuid.UUID `json:"id"`
	ListingID       uuid.UUID `json:"listing_id"`
	HostID          uuid.UUID `json:"-"`
	Tier            string    `json:"tier"`
	TierLevel       int       `json:"tier_level"`
	PriceCents      int       `json:"price_cents"`
	Currency        string    `json:"currency"`
	Status          string    `json:"status"`
	AutoRenew       bool      `json:"auto_renew"`
	StartsAt        time.Time `json:"starts_at"`
	EndsAt          time.Time `json:"ends_at"`
	PeriodsPaid     int       `json:"periods_paid"`
	PaymentIntentID string    `json:"-"`
}

type Overview struct {
	Tiers  []Tier  `json:"tiers"`
	Boosts []Boost `json:"boosts"`
}

type ListingState struct {
	HostID    uuid.UUID
	Published bool
}

type DueBoost struct {
	ID     uuid.UUID
	HostID uuid.UUID
}

type Store interface {
	Listing(ctx context.Context, hostID, listingID uuid.UUID) (ListingState, error)
	Create(ctx context.Context, boost Boost) error
	ActiveForHost(ctx context.Context, hostID uuid.UUID, now time.Time) ([]Boost, error)
	Get(ctx context.Context, hostID, boostID uuid.UUID) (Boost, bool, error)
	SetAutoRenew(ctx context.Context, hostID, listingID uuid.UUID, autoRenew bool, now time.Time) (Boost, error)
	// Extend and End change a boost only while it is still active with the
	// periods paid that the caller saw, so two workers cannot both renew it.
	Extend(ctx context.Context, boost Boost, endsAt time.Time, paymentIntentID string) error
	End(ctx context.Context, boost Boost) error
	Due(ctx context.Context, limit int) ([]DueBoost, error)
}

type Charger interface {
	ChargeOnce(ctx context.Context, charge hostbilling.OneOffCharge) (string, error)
	RefundOnce(ctx context.Context, paymentIntentID, reference string) error
	HasCard(ctx context.Context, hostID uuid.UUID) (bool, error)
	OnHold(ctx context.Context, hostID uuid.UUID) (bool, error)
}
