package timezones

import (
	"context"
	"errors"

	"github.com/google/uuid"
)

var ErrNotDatabaseAdmin = errors.New("connect as the database admin: row security hides listings from this role")

type Finder interface {
	GetTimezoneName(longitude, latitude float64) string
}

type Locator interface {
	ZoneAt(latitude, longitude float64) (string, bool)
}

type BackfillStore interface {
	ListingsOnZone(ctx context.Context, zone string) ([]ListingZone, error)
	MoveListings(ctx context.Context, from string, moves []Move) ([]uuid.UUID, error)
}

type ListingZone struct {
	ID              uuid.UUID
	City            string
	Region          string
	Latitude        float64
	Longitude       float64
	HasArrivalGuide bool
	OpenBookings    int
}

type Move struct {
	ListingZone
	Zone string
}

type BackfillReport struct {
	Checked       int
	Ready         []Move
	HostMustCheck []Move
	Unsupported   []ListingZone
	Changed       []uuid.UUID
}
