package pricing

import (
	"context"
	"errors"
	"time"

	"github.com/google/uuid"
)

const (
	minNightlyCents     = 100
	maxNightlyCents     = 10_000_000
	maxRangeNights      = 366
	furthestNightsAhead = 730
)

var (
	ErrListingNotFound = errors.New("listing not found")
	ErrNotListingOwner = errors.New("only the host can change these prices")
	ErrInvalidDates    = errors.New("choose a start date and a later end date")
	ErrPastDates       = errors.New("you cannot change prices for past dates")
	ErrRangeTooLong    = errors.New("change up to one year of dates at a time, within the next two years")
	ErrInvalidPrice    = errors.New("enter a price from $1 to $100,000")
	ErrInvalidMinimum  = errors.New("the minimum stay must be from 1 to 90 nights")
	ErrUnpriced        = errors.New("this place has no price yet")
)

type Night struct {
	Date       string `json:"date"`
	PriceCents int    `json:"price_cents"`
}

type Quote struct {
	Nights           []Night `json:"nights"`
	StayCents        int     `json:"stay_cents"`
	CleaningFeeCents int     `json:"cleaning_fee_cents"`
	TotalCents       int     `json:"total_cents"`
	MinimumNights    int     `json:"minimum_nights"`
	Currency         string  `json:"currency"`
}

type Rate struct {
	Date          string `json:"date"`
	PriceCents    *int   `json:"price_cents"`
	MinimumNights *int   `json:"minimum_nights"`
}

type Rates struct {
	BasePriceCents int    `json:"base_price_cents"`
	MinimumNights  int    `json:"minimum_nights"`
	Rates          []Rate `json:"rates"`
}

type Dates struct {
	From time.Time
	To   time.Time
}

type Change struct {
	Dates
	PriceCents    *int
	MinimumNights *int
}

type Store interface {
	Quote(ctx context.Context, listingID uuid.UUID, stay Dates) (Quote, error)
	TimeZone(ctx context.Context, hostID, listingID uuid.UUID) (string, error)
	Rates(ctx context.Context, hostID, listingID uuid.UUID, dates Dates) (Rates, error)
	SetRates(ctx context.Context, hostID, listingID uuid.UUID, change Change) error
}

type Manager interface {
	Quote(ctx context.Context, listingID uuid.UUID, stay Dates) (Quote, error)
	Rates(ctx context.Context, hostID, listingID uuid.UUID, dates Dates) (Rates, error)
	SetRates(ctx context.Context, hostID, listingID uuid.UUID, change Change) (Rates, error)
}
