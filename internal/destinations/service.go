package destinations

import (
	"context"
	"errors"
	"fmt"
	"math"
	"os"
	"slices"
	"sort"
	"strings"
	"sync"
	"time"
	"unicode"

	"golang.org/x/text/runes"
	"golang.org/x/text/transform"
	"golang.org/x/text/unicode/norm"
)

var (
	ErrEmptyQuery          = errors.New("type a place to search")
	ErrUnknownDestination  = errors.New("we could not find that place")
	ErrGeocoderUnavailable = errors.New("place lookup is unavailable")
)

const (
	defaultGeoapifyURL  = "https://api.geoapify.com"
	defaultUserAgent    = "BetterGuests/1.0 (destination search)"
	kmPerDegree         = 111.32
	townRadiusKm        = 25
	neighborhoodRadius  = 10
	wideAreaMarginKm    = 5
	maxSuggestions      = 6
	placesLifetime      = time.Minute
	geocodeLifetime     = 24 * time.Hour
	maxCachedGeocodes   = 512
	shortestFuzzyLength = 5
)

// usStates lists every state with its postal code. Listings store the full
// state name in region, so a state search matches the listing's own field.
var usStates = []State{
	{"AL", "Alabama"}, {"AK", "Alaska"}, {"AZ", "Arizona"}, {"AR", "Arkansas"}, {"CA", "California"},
	{"CO", "Colorado"}, {"CT", "Connecticut"}, {"DE", "Delaware"}, {"DC", "District of Columbia"},
	{"FL", "Florida"}, {"GA", "Georgia"}, {"HI", "Hawaii"}, {"ID", "Idaho"}, {"IL", "Illinois"},
	{"IN", "Indiana"}, {"IA", "Iowa"}, {"KS", "Kansas"}, {"KY", "Kentucky"}, {"LA", "Louisiana"},
	{"ME", "Maine"}, {"MD", "Maryland"}, {"MA", "Massachusetts"}, {"MI", "Michigan"}, {"MN", "Minnesota"},
	{"MS", "Mississippi"}, {"MO", "Missouri"}, {"MT", "Montana"}, {"NE", "Nebraska"}, {"NV", "Nevada"},
	{"NH", "New Hampshire"}, {"NJ", "New Jersey"}, {"NM", "New Mexico"}, {"NY", "New York"},
	{"NC", "North Carolina"}, {"ND", "North Dakota"}, {"OH", "Ohio"}, {"OK", "Oklahoma"}, {"OR", "Oregon"},
	{"PA", "Pennsylvania"}, {"RI", "Rhode Island"}, {"SC", "South Carolina"}, {"SD", "South Dakota"},
	{"TN", "Tennessee"}, {"TX", "Texas"}, {"UT", "Utah"}, {"VT", "Vermont"}, {"VA", "Virginia"},
	{"WA", "Washington"}, {"WV", "West Virginia"}, {"WI", "Wisconsin"}, {"WY", "Wyoming"},
}

// Geocoder result types that name an area someone could stay in. Streets,
// buildings and businesses are never a destination: "Smokey Mountains Street"
// in North Carolina is not the Smoky Mountains.
var areaResultTypes = map[string]Kind{
	"city":     KindCity,
	"postcode": KindCity,
	"suburb":   KindNeighborhood,
	"district": KindNeighborhood,
	"county":   KindCounty,
	"state":    KindState,
}

type DestinationService struct {
	catalog  Catalog
	places   PlaceLister
	geocoder Geocoder
	now      func() time.Time

	mu           sync.Mutex
	placesCache  []ListingPlace
	placesExpiry time.Time
	geocodes     map[string]cachedPlaces
}

func ConfigFromEnv() GeoapifyConfig {
	return GeoapifyConfig{
		BaseURL:   defaultGeoapifyURL,
		APIKey:    strings.TrimSpace(os.Getenv("GEOAPIFY_API_KEY")),
		UserAgent: defaultUserAgent,
	}
}

func NewDestinationService(catalog Catalog, places PlaceLister, geocoder Geocoder) *DestinationService {
	return &DestinationService{catalog: catalog, places: places, geocoder: geocoder, now: time.Now, geocodes: map[string]cachedPlaces{}}
}

// Normalize folds a search to plain lowercase words: accents and punctuation go,
// runs of spaces become one, and a leading "the" is dropped ("The Smokies").
func Normalize(text string) string {
	folded, _, err := transform.String(transform.Chain(norm.NFD, runes.Remove(runes.In(unicode.Mn)), norm.NFC), text)
	if err != nil {
		folded = text
	}
	words := strings.FieldsFunc(strings.ToLower(folded), func(r rune) bool {
		return !unicode.IsLetter(r) && !unicode.IsDigit(r)
	})
	if len(words) > 1 && words[0] == "the" {
		words = words[1:]
	}
	return strings.Join(words, " ")
}

// EditDistance counts single-letter insertions, deletions, substitutions and
// swaps of neighbours between two strings.
func EditDistance(first, second string) int {
	a, b := []rune(first), []rune(second)
	rows := make([][]int, len(a)+1)
	for i := range rows {
		rows[i] = make([]int, len(b)+1)
		rows[i][0] = i
	}
	for j := range rows[0] {
		rows[0][j] = j
	}
	for i := 1; i <= len(a); i++ {
		for j := 1; j <= len(b); j++ {
			cost := 1
			if a[i-1] == b[j-1] {
				cost = 0
			}
			rows[i][j] = min(rows[i-1][j]+1, rows[i][j-1]+1, rows[i-1][j-1]+cost)
			if i > 1 && j > 1 && a[i-1] == b[j-2] && a[i-2] == b[j-1] {
				rows[i][j] = min(rows[i][j], rows[i-2][j-2]+1)
			}
		}
	}
	return rows[len(a)][len(b)]
}

// allowedEdits is how many typos a name of this length tolerates. Short names
// tolerate none, so "zion" never turns into "ohio".
func allowedEdits(name string) int {
	length := len([]rune(name))
	switch {
	case length < shortestFuzzyLength:
		return 0
	case length < 9:
		return 1
	default:
		return 2
	}
}

type candidate struct {
	alias       string
	destination func() Destination
	listings    int
	priority    int
	state       string
}

func (service *DestinationService) Resolve(ctx context.Context, text string) (Destination, error) {
	query := Normalize(text)
	if query == "" {
		return Destination{}, ErrEmptyQuery
	}
	places, err := service.listingPlaces(ctx)
	if err != nil {
		return Destination{}, err
	}
	candidates := service.candidates(places)
	city, stateHint := splitStateSuffix(query)
	for _, wanted := range []string{query, city} {
		for _, option := range candidates {
			if option.alias == wanted && (wanted == query || option.matchesState(stateHint)) {
				return option.destination(), nil
			}
		}
	}
	if best, ok := closest(query, candidates); ok {
		destination := best.destination()
		destination.Corrected = strings.TrimSpace(text)
		return destination, nil
	}
	return service.geocode(ctx, strings.TrimSpace(text))
}

func (option candidate) matchesState(state string) bool {
	return state == "" || strings.EqualFold(option.state, state)
}

func closest(query string, candidates []candidate) (candidate, bool) {
	var best candidate
	bestDistance := math.MaxInt
	for _, option := range candidates {
		distance := EditDistance(query, option.alias)
		if distance > allowedEdits(option.alias) || distance == 0 {
			continue
		}
		if distance < bestDistance || (distance == bestDistance && option.priority < best.priority) {
			best, bestDistance = option, distance
		}
	}
	return best, bestDistance != math.MaxInt
}

// splitStateSuffix turns "gatlinburg tn" or "gatlinburg tennessee" into the
// town and the state's full name.
func splitStateSuffix(query string) (string, string) {
	for _, state := range usStates {
		for _, suffix := range []string{" " + strings.ToLower(state.Code), " " + strings.ToLower(state.Name)} {
			if strings.HasSuffix(query, suffix) && len(query) > len(suffix) {
				return strings.TrimSuffix(query, suffix), state.Name
			}
		}
	}
	return query, ""
}

func (service *DestinationService) candidates(places []ListingPlace) []candidate {
	options := []candidate{}
	for _, entry := range service.catalog.Entries() {
		destination := fromCatalog(entry)
		count := 0
		for _, place := range places {
			if destination.Area != nil && destination.Area.contains(place.Center) {
				count += place.Listings
			}
		}
		for _, alias := range entry.Aliases {
			options = append(options, candidate{alias: Normalize(alias), destination: func() Destination { return destination }, listings: count, priority: 0})
		}
	}
	for _, state := range usStates {
		destination := fromState(state, places)
		count := 0
		for _, place := range places {
			if strings.EqualFold(place.Region, state.Name) {
				count += place.Listings
			}
		}
		get := func() Destination { return destination }
		options = append(options, candidate{alias: Normalize(state.Name), destination: get, listings: count, priority: 1})
		options = append(options, candidate{alias: strings.ToLower(state.Code), destination: get, listings: count, priority: 1})
	}
	for _, place := range places {
		destination := fromListingPlace(place)
		options = append(options, candidate{alias: Normalize(place.City), destination: func() Destination { return destination }, listings: place.Listings, priority: 2, state: place.Region})
	}
	return options
}

func fromCatalog(entry CatalogEntry) Destination {
	bounds := entry.Bounds
	area := bounds.expanded(entry.MarginKm)
	return Destination{
		ID: entry.ID, Name: entry.Name, Label: entry.Label, Kind: entry.Kind, Source: SourceCatalog,
		Center: bounds.center(), Bounds: &bounds, Area: &area,
	}
}

func fromState(state State, places []ListingPlace) Destination {
	destination := Destination{
		ID: "state:" + strings.ToLower(state.Code), Name: state.Name, Label: state.Name + ", United States",
		Kind: KindState, Source: SourceState, Region: state.Name,
	}
	var framed *Bounds
	for _, place := range places {
		if !strings.EqualFold(place.Region, state.Name) {
			continue
		}
		around := aroundPoint(place.Center, townRadiusKm)
		if framed == nil {
			framed = &around
			continue
		}
		joined := framed.union(around)
		framed = &joined
	}
	if framed != nil {
		destination.Bounds = framed
		destination.Center = framed.center()
	}
	return destination
}

func fromListingPlace(place ListingPlace) Destination {
	area := aroundPoint(place.Center, townRadiusKm)
	label := place.City
	if place.Region != "" {
		label += ", " + place.Region
	}
	return Destination{
		ID: "city:" + Normalize(place.City) + ":" + Normalize(place.Region), Name: place.City, Label: label,
		Kind: KindCity, Source: SourceListings, Center: place.Center, Bounds: &area, Area: &area,
	}
}

func (service *DestinationService) geocode(ctx context.Context, text string) (Destination, error) {
	if service.geocoder == nil {
		return Destination{}, ErrUnknownDestination
	}
	key := Normalize(text)
	service.mu.Lock()
	cached, found := service.geocodes[key]
	service.mu.Unlock()
	places := cached.places
	if !found || service.now().After(cached.expires) {
		fresh, err := service.geocoder.Geocode(ctx, text)
		if err != nil {
			return Destination{}, err
		}
		places = fresh
		service.mu.Lock()
		if len(service.geocodes) >= maxCachedGeocodes {
			service.geocodes = map[string]cachedPlaces{}
		}
		service.geocodes[key] = cachedPlaces{places: places, expires: service.now().Add(geocodeLifetime)}
		service.mu.Unlock()
	}
	for _, place := range places {
		kind, isArea := areaResultTypes[place.ResultType]
		if !isArea || (place.Country != "" && place.Country != "US") {
			continue
		}
		return fromGeocoded(place, kind), nil
	}
	return Destination{}, ErrUnknownDestination
}

func fromGeocoded(place GeocodedPlace, kind Kind) Destination {
	destination := Destination{
		ID:   fmt.Sprintf("geo:%s:%.4f,%.4f", kind, place.Center.Latitude, place.Center.Longitude),
		Name: place.Name, Label: place.Label, Kind: kind, Source: SourceGeocoder, Center: place.Center,
	}
	if destination.Name == "" {
		destination.Name = place.Label
	}
	if kind == KindState {
		destination.Region = place.Region
		if destination.Region == "" {
			destination.Region = place.Name
		}
	}
	radius := map[Kind]float64{KindCity: townRadiusKm, KindNeighborhood: neighborhoodRadius}[kind]
	area := aroundPoint(place.Center, radius)
	if place.Bounds != nil {
		bounds := *place.Bounds
		destination.Bounds = &bounds
		if radius > 0 {
			area = area.union(bounds)
		} else {
			area = bounds.expanded(wideAreaMarginKm)
		}
	} else if radius == 0 {
		area = aroundPoint(place.Center, townRadiusKm)
	}
	destination.Area = &area
	if destination.Bounds == nil {
		destination.Bounds = &area
	}
	return destination
}

// Suggest lists destinations as someone types, from places that have homes and
// from the catalog. It never calls the geocoder, so typing costs nothing outside.
func (service *DestinationService) Suggest(ctx context.Context, text string) ([]Suggestion, error) {
	query := Normalize(text)
	if query == "" {
		return []Suggestion{}, nil
	}
	places, err := service.listingPlaces(ctx)
	if err != nil {
		return nil, err
	}
	type scored struct {
		suggestion Suggestion
		score      int
		priority   int
	}
	best := map[string]scored{}
	for _, option := range service.candidates(places) {
		score, ok := suggestionScore(query, option.alias)
		if !ok {
			continue
		}
		destination := option.destination()
		if destination.Kind == KindState && option.listings == 0 {
			continue
		}
		current, seen := best[destination.ID]
		if seen && current.score <= score {
			continue
		}
		best[destination.ID] = scored{suggestion: Suggestion{Destination: destination, Listings: option.listings}, score: score, priority: option.priority}
	}
	ranked := make([]scored, 0, len(best))
	for _, item := range best {
		ranked = append(ranked, item)
	}
	sort.Slice(ranked, func(i, j int) bool {
		first, second := ranked[i], ranked[j]
		if first.score != second.score {
			return first.score < second.score
		}
		if first.suggestion.Listings != second.suggestion.Listings {
			return first.suggestion.Listings > second.suggestion.Listings
		}
		if first.priority != second.priority {
			return first.priority < second.priority
		}
		return first.suggestion.Name < second.suggestion.Name
	})
	suggestions := make([]Suggestion, 0, min(len(ranked), maxSuggestions))
	for _, item := range ranked[:min(len(ranked), maxSuggestions)] {
		suggestions = append(suggestions, item.suggestion)
	}
	return suggestions, nil
}

// suggestionScore ranks how well what was typed matches a name: the whole name,
// then the start of the name, then the start of a word, then a typo.
func suggestionScore(query, alias string) (int, bool) {
	switch {
	case alias == query:
		return 0, true
	case strings.HasPrefix(alias, query):
		return 1, true
	case len(query) >= 3 && slices.ContainsFunc(strings.Fields(alias), func(word string) bool { return strings.HasPrefix(word, query) }):
		return 2, true
	}
	prefix := string([]rune(alias)[:min(len([]rune(alias)), len([]rune(query)))])
	if distance := EditDistance(query, prefix); len([]rune(query)) >= shortestFuzzyLength && distance <= allowedEdits(query) {
		return 3 + distance, true
	}
	return 0, false
}

func (service *DestinationService) listingPlaces(ctx context.Context) ([]ListingPlace, error) {
	service.mu.Lock()
	if service.placesCache != nil && service.now().Before(service.placesExpiry) {
		cached := service.placesCache
		service.mu.Unlock()
		return cached, nil
	}
	service.mu.Unlock()
	places, err := service.places.ListingPlaces(ctx)
	if err != nil {
		return nil, fmt.Errorf("load listing places: %w", err)
	}
	service.mu.Lock()
	service.placesCache, service.placesExpiry = places, service.now().Add(placesLifetime)
	service.mu.Unlock()
	return places, nil
}

func (bounds Bounds) valid() bool {
	return bounds.South >= -90 && bounds.North <= 90 && bounds.South <= bounds.North &&
		bounds.West >= -180 && bounds.East <= 180 && bounds.West <= bounds.East
}

func (bounds Bounds) center() Point {
	return Point{Latitude: (bounds.South + bounds.North) / 2, Longitude: (bounds.West + bounds.East) / 2}
}

func (bounds Bounds) contains(point Point) bool {
	return point.Latitude >= bounds.South && point.Latitude <= bounds.North &&
		point.Longitude >= bounds.West && point.Longitude <= bounds.East
}

func (bounds Bounds) union(other Bounds) Bounds {
	return Bounds{
		West: min(bounds.West, other.West), South: min(bounds.South, other.South),
		East: max(bounds.East, other.East), North: max(bounds.North, other.North),
	}
}

func (bounds Bounds) expanded(km float64) Bounds {
	latitudeMargin := km / kmPerDegree
	middle := (bounds.South + bounds.North) / 2
	longitudeMargin := km / (kmPerDegree * math.Cos(middle*math.Pi/180))
	return Bounds{
		West: max(bounds.West-longitudeMargin, -180), South: max(bounds.South-latitudeMargin, -90),
		East: min(bounds.East+longitudeMargin, 180), North: min(bounds.North+latitudeMargin, 90),
	}
}

func aroundPoint(point Point, km float64) Bounds {
	return Bounds{West: point.Longitude, East: point.Longitude, South: point.Latitude, North: point.Latitude}.expanded(km)
}
