package destinations

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"
)

// TestGeocoderRefusesAnyHostButGeoapify proves the destination of the request is
// pinned: whatever the search text or a misconfigured BaseURL, the geocoder only
// ever calls api.geoapify.com, so user input cannot redirect it (SSRF).
func TestGeocoderRefusesAnyHostButGeoapify(t *testing.T) {
	var reached bool
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		reached = true
		_, _ = w.Write([]byte(`{"results":[]}`))
	}))
	defer server.Close()

	// A BaseURL pointing anywhere but Geoapify must be refused before any request.
	geocoder := NewGeoapifyGeocoder(GeoapifyConfig{BaseURL: server.URL, APIKey: "k", UserAgent: "t"}, server.Client())
	_, err := geocoder.Geocode(context.Background(), "smoky mountains")
	if !errors.Is(err, ErrGeocoderUnavailable) {
		t.Fatalf("err = %v, want the request refused", err)
	}
	if reached {
		t.Fatal("the geocoder sent a request to a non-Geoapify host")
	}

	// An http (not https) Geoapify URL is refused too.
	plain := NewGeoapifyGeocoder(GeoapifyConfig{BaseURL: "http://api.geoapify.com", APIKey: "k", UserAgent: "t"}, server.Client())
	if _, err := plain.Geocode(context.Background(), "x"); !errors.Is(err, ErrGeocoderUnavailable) {
		t.Fatalf("plain http err = %v, want refused", err)
	}
}
