package destinations

import (
	"context"
	"time"
)

// Kind says what sort of place a destination is. It decides how wide the search
// area is: a town includes the towns around it, a national park includes its
// gateway towns, a state is matched on the listing's own state.
type Kind string

const (
	KindRegion       Kind = "region"
	KindNationalPark Kind = "national_park"
	KindMountains    Kind = "mountains"
	KindIsland       Kind = "island"
	KindLake         Kind = "lake"
	KindState        Kind = "state"
	KindCounty       Kind = "county"
	KindCity         Kind = "city"
	KindNeighborhood Kind = "neighborhood"
)

// Source says how a destination was resolved, so a reviewer can tell a curated
// answer from a geocoder guess.
type Source string

const (
	SourceCatalog  Source = "catalog"
	SourceState    Source = "state"
	SourceListings Source = "listings"
	SourceGeocoder Source = "geocoder"
)

// Bounds is a box in degrees: west, south, east, north.
type Bounds struct {
	West  float64 `json:"west"`
	South float64 `json:"south"`
	East  float64 `json:"east"`
	North float64 `json:"north"`
}

type Point struct {
	Latitude  float64 `json:"lat"`
	Longitude float64 `json:"lon"`
}

// Destination is what a search resolves to. Bounds frames the map; Area is the
// box listings must fall in (Bounds plus the gateway margin for the kind). When
// Region is set, listings in that state match too.
type Destination struct {
	ID        string  `json:"id"`
	Name      string  `json:"name"`
	Label     string  `json:"label"`
	Kind      Kind    `json:"kind"`
	Source    Source  `json:"source"`
	Center    Point   `json:"center"`
	Bounds    *Bounds `json:"bounds,omitempty"`
	Area      *Bounds `json:"area,omitempty"`
	Region    string  `json:"region,omitempty"`
	Corrected string  `json:"corrected_from,omitempty"`
}

type Suggestion struct {
	Destination
	Listings int `json:"listing_count"`
}

// CatalogEntry is one reviewed destination. Bounds come from the OpenStreetMap
// boundary of the place (see catalog.json for the relation id of each entry).
type CatalogEntry struct {
	ID       string   `json:"id"`
	Name     string   `json:"name"`
	Label    string   `json:"label"`
	Kind     Kind     `json:"kind"`
	Aliases  []string `json:"aliases"`
	Bounds   Bounds   `json:"bounds"`
	MarginKm float64  `json:"margin_km"`
	OSM      string   `json:"osm"`
}

type State struct {
	Code string
	Name string
}

// ListingPlace is a town that has at least one published listing.
type ListingPlace struct {
	City     string
	Region   string
	Center   Point
	Listings int
}

// GeocodedPlace is a geocoder answer reduced to what search needs.
type GeocodedPlace struct {
	Name       string
	Label      string
	Region     string
	Country    string
	ResultType string
	Center     Point
	Bounds     *Bounds
}

type GeoapifyConfig struct {
	BaseURL   string
	APIKey    string
	UserAgent string
}

type Catalog interface {
	Entries() []CatalogEntry
}

type PlaceLister interface {
	ListingPlaces(ctx context.Context) ([]ListingPlace, error)
}

type Geocoder interface {
	Geocode(ctx context.Context, text string) ([]GeocodedPlace, error)
}

type Resolver interface {
	Resolve(ctx context.Context, text string) (Destination, error)
}

type Suggester interface {
	Suggest(ctx context.Context, text string) ([]Suggestion, error)
}

type cachedPlaces struct {
	places  []GeocodedPlace
	expires time.Time
}
