package listings

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/destinations"
)

type searcherStub struct {
	result SearchResult
	got    *SearchFilter
}

func (stub *searcherStub) Search(_ context.Context, filter SearchFilter) (SearchResult, error) {
	stub.got = &filter
	return stub.result, nil
}

type resolverStub struct {
	destination destinations.Destination
	err         error
	asked       string
}

func (stub *resolverStub) Resolve(_ context.Context, text string) (destinations.Destination, error) {
	stub.asked = text
	return stub.destination, stub.err
}

func (stub *resolverStub) Suggest(context.Context, string) ([]destinations.Suggestion, error) {
	return []destinations.Suggestion{{Destination: destinations.Destination{ID: "great-smoky-mountains"}, Listings: 4}}, nil
}

func runSearch(t *testing.T, handler *HTTPHandler, query string) (int, searchResponse) {
	t.Helper()
	recorder := httptest.NewRecorder()
	handler.Search(recorder, httptest.NewRequest(http.MethodGet, "/api/v1/listings/search?"+query, nil))
	var body searchResponse
	if recorder.Code == http.StatusOK {
		if err := json.NewDecoder(recorder.Body).Decode(&body); err != nil {
			t.Fatal(err)
		}
	}
	return recorder.Code, body
}

func TestSearchSaysWhyNothingCameBack(t *testing.T) {
	smokies := destinations.Destination{ID: "great-smoky-mountains", Center: destinations.Point{Latitude: 35.63, Longitude: -83.5},
		Area: &destinations.Bounds{West: -84.2, South: 35.2, East: -82.8, North: 36.0}}
	cases := map[string]struct {
		counts SearchCounts
		err    error
		want   SearchStatus
	}{
		"homes match":              {counts: SearchCounts{InArea: 4, FitGuests: 4, Matching: 4}, want: SearchOK},
		"no homes in the area":     {counts: SearchCounts{}, want: SearchNoListingsInArea},
		"homes too small":          {counts: SearchCounts{InArea: 4}, want: SearchTooManyGuests},
		"homes booked those dates": {counts: SearchCounts{InArea: 4, FitGuests: 4}, want: SearchUnavailableForDates},
		"place not found":          {err: destinations.ErrUnknownDestination, want: SearchUnknownDestination},
		"geocoder down":            {err: destinations.ErrGeocoderUnavailable, want: SearchGeocoderUnavailable},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			searcher := &searcherStub{result: SearchResult{Listings: []PublicListing{}, Counts: test.counts}}
			resolver := &resolverStub{destination: smokies, err: test.err}
			handler := NewHTTPHandler(nil).WithSearch(searcher, resolver, resolver)
			code, body := runSearch(t, handler, "q=Smokey+Mountains&guests=2&check_in=2027-01-08&check_out=2027-01-10")
			if code != http.StatusOK || body.Status != test.want {
				t.Fatalf("code = %d status = %s, want %s", code, body.Status, test.want)
			}
			if test.err == nil && (searcher.got.Area == nil || searcher.got.Area.North != 36.0 || searcher.got.Guests != 2 || searcher.got.CheckIn == nil) {
				t.Fatalf("filter = %+v", searcher.got)
			}
			if errors.Is(test.err, destinations.ErrUnknownDestination) && len(body.Suggestions) == 0 {
				t.Fatal("an unknown place must come back with suggestions")
			}
		})
	}
}

func TestSearchThisAreaUsesTheMapBoxInsteadOfTheDestination(t *testing.T) {
	searcher := &searcherStub{result: SearchResult{Listings: []PublicListing{}, Counts: SearchCounts{InArea: 1, FitGuests: 1, Matching: 1}}}
	resolver := &resolverStub{}
	handler := NewHTTPHandler(nil).WithSearch(searcher, resolver, resolver)
	code, body := runSearch(t, handler, "q=Smokey+Mountains&bbox=-83.7,35.6,-83.2,35.95")
	if code != http.StatusOK || body.Status != SearchOK || body.Destination != nil {
		t.Fatalf("code = %d body = %+v", code, body)
	}
	if resolver.asked != "" {
		t.Fatal("a map box search must not resolve the text again")
	}
	if box := searcher.got.Area; box == nil || box.West != -83.7 || box.North != 35.95 || searcher.got.Center == nil {
		t.Fatalf("area = %+v", searcher.got)
	}
}

func TestSearchRejectsBadInput(t *testing.T) {
	handler := NewHTTPHandler(nil).WithSearch(&searcherStub{}, &resolverStub{}, &resolverStub{})
	for _, query := range []string{
		"bbox=1,2,3", "bbox=-80,40,-90,30", "bbox=a,b,c,d", "bbox=-200,0,0,10",
		"guests=0", "guests=999", "check_in=2027-01-08", "check_in=2027-01-10&check_out=2027-01-08",
		"check_in=01/08/2027&check_out=01/10/2027",
	} {
		if code, _ := runSearch(t, handler, query); code != http.StatusBadRequest {
			t.Fatalf("%s answered %d", query, code)
		}
	}
}
