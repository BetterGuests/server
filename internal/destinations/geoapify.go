package destinations

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"time"
)

const (
	geoapifySearchPath       = "/v1/geocode/search"
	geoapifyHost             = "api.geoapify.com"
	geoapifyTimeout          = 5 * time.Second
	geoapifyMaxResponseBytes = 1 << 20
	geoapifyResultLimit      = "5"
)

type geoapifyResult struct {
	Name        string  `json:"name"`
	Formatted   string  `json:"formatted"`
	State       string  `json:"state"`
	CountryCode string  `json:"country_code"`
	ResultType  string  `json:"result_type"`
	Lat         float64 `json:"lat"`
	Lon         float64 `json:"lon"`
	BBox        *struct {
		Lon1 float64 `json:"lon1"`
		Lat1 float64 `json:"lat1"`
		Lon2 float64 `json:"lon2"`
		Lat2 float64 `json:"lat2"`
	} `json:"bbox"`
}

type geoapifyResponse struct {
	Results []geoapifyResult `json:"results"`
}

// GeoapifyGeocoder looks up places the catalog and the listings do not name.
// It uses the same Geoapify account as nearby places (GEOAPIFY_API_KEY).
type GeoapifyGeocoder struct {
	config GeoapifyConfig
	client *http.Client
}

func NewGeoapifyGeocoder(config GeoapifyConfig, client *http.Client) *GeoapifyGeocoder {
	if client == nil {
		client = &http.Client{}
	}
	return &GeoapifyGeocoder{config: config, client: client}
}

func (geocoder *GeoapifyGeocoder) Geocode(ctx context.Context, text string) ([]GeocodedPlace, error) {
	if geocoder.config.APIKey == "" {
		return nil, fmt.Errorf("%w: no geoapify api key configured", ErrGeocoderUnavailable)
	}
	ctx, cancel := context.WithTimeout(ctx, geoapifyTimeout)
	defer cancel()
	params := url.Values{
		"text":   {text},
		"filter": {"countrycode:us"},
		"format": {"json"},
		"limit":  {geoapifyResultLimit},
		"lang":   {"en"},
		"apiKey": {geocoder.config.APIKey},
	}
	// Build the URL from a parsed base and set the query separately, so the
	// search text (and any other field) can only ever land in the query string,
	// never in the host or path. Then refuse any host but Geoapify's: a
	// misconfigured BaseURL can never turn this into a request somewhere else.
	base, err := url.Parse(strings.TrimRight(geocoder.config.BaseURL, "/") + geoapifySearchPath)
	if err != nil {
		return nil, fmt.Errorf("parse geocode base url: %w", err)
	}
	if base.Scheme != "https" || base.Hostname() != geoapifyHost {
		return nil, fmt.Errorf("%w: geocoder host is not %s", ErrGeocoderUnavailable, geoapifyHost)
	}
	base.RawQuery = params.Encode()
	// #nosec G704 -- base.Hostname() is checked against geoapifyHost above, and the
	// search text is carried only in RawQuery, so it cannot change the destination.
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, base.String(), nil)
	if err != nil {
		return nil, fmt.Errorf("build geocode request: %w", err)
	}
	request.Header.Set("Accept", "application/json")
	request.Header.Set("User-Agent", geocoder.config.UserAgent)
	// #nosec G704 -- request URL host is pinned to geoapifyHost (checked above).
	response, err := geocoder.client.Do(request)
	if err != nil {
		return nil, fmt.Errorf("%w: %w", ErrGeocoderUnavailable, withoutURL(err))
	}
	defer func() { _ = response.Body.Close() }()
	if response.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("%w: geoapify answered %d", ErrGeocoderUnavailable, response.StatusCode)
	}
	var body geoapifyResponse
	if err := json.NewDecoder(io.LimitReader(response.Body, geoapifyMaxResponseBytes)).Decode(&body); err != nil {
		return nil, fmt.Errorf("%w: decode geocode response: %w", ErrGeocoderUnavailable, err)
	}
	places := make([]GeocodedPlace, 0, len(body.Results))
	for _, result := range body.Results {
		place := GeocodedPlace{
			Name:       result.Name,
			Label:      result.Formatted,
			Region:     result.State,
			Country:    strings.ToUpper(result.CountryCode),
			ResultType: result.ResultType,
			Center:     Point{Latitude: result.Lat, Longitude: result.Lon},
		}
		if box := result.BBox; box != nil {
			bounds := Bounds{
				West: min(box.Lon1, box.Lon2), East: max(box.Lon1, box.Lon2),
				South: min(box.Lat1, box.Lat2), North: max(box.Lat1, box.Lat2),
			}
			if bounds.valid() {
				place.Bounds = &bounds
			}
		}
		places = append(places, place)
	}
	return places, nil
}

func withoutURL(err error) error {
	var urlError *url.Error
	if errors.As(err, &urlError) {
		return urlError.Err
	}
	return err
}
