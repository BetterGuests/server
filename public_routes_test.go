package main

import (
	"net/http"
	"net/http/httptest"
	"os"
	"regexp"
	"slices"
	"testing"
)

// Everything under /api/v1/ needs a sign-in unless it is registered on the
// outer mux. This list is the whole public surface: adding to it is a decision.
var publicRoutes = []string{
	"GET /api/v1/calendars/{file}",
	"GET /api/v1/destinations/resolve",
	"GET /api/v1/destinations/suggest",
	"GET /api/v1/email/unsubscribe",
	"GET /api/v1/features",
	"GET /api/v1/listings",
	"GET /api/v1/listings/featured",
	"GET /api/v1/listings/search",
	"GET /api/v1/listings/{listing_id}",
	"GET /api/v1/listings/{listing_id}/booked-dates",
	"GET /api/v1/listings/{listing_id}/cover",
	"GET /api/v1/listings/{listing_id}/nearby",
	"GET /api/v1/listings/{listing_id}/quote",
	"GET /api/v1/listings/{listing_id}/reviews",
	"GET /api/v1/listings/{listing_id}/reviews/summary",
	"GET /api/v1/realtime", // signs in with its first message
	"GET /api/v1/reviews",
	"GET /api/v1/users/{user_id}",
	"GET /health",
	"GET /ready",
	"POST /api/v1/email/unsubscribe",
	"POST /api/v1/search/interpret",
	"POST /api/v1/waitlist",
}

func TestOnlyListedRoutesArePublic(t *testing.T) {
	source, err := os.ReadFile("routes.go")
	if err != nil {
		t.Fatal(err)
	}
	var found []string
	for _, match := range regexp.MustCompile(`(?m)^\s*mux\.Handle(?:Func)?\("([^"]+)", (.*)$`).FindAllStringSubmatch(string(source), -1) {
		if !regexp.MustCompile(`^deps\.authenticate\(`).MatchString(match[2]) {
			found = append(found, match[1])
		}
	}
	slices.Sort(found)
	if !slices.Equal(found, publicRoutes) {
		t.Fatalf("public routes changed.\n got: %q\nwant: %q", found, publicRoutes)
	}
}

func TestEverySignedInRouteTurnsAwayStrangers(t *testing.T) {
	source, err := os.ReadFile("routes.go")
	if err != nil {
		t.Fatal(err)
	}
	mux := http.NewServeMux()
	mux.Handle("/api/v1/", http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(http.StatusUnauthorized) }))
	for _, pattern := range publicRoutes {
		mux.HandleFunc(pattern, func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(http.StatusOK) })
	}
	routes := regexp.MustCompile(`(?m)^\s*api\.Handle(?:Func)?\("([A-Z]+) ([^"]+)"`).FindAllStringSubmatch(string(source), -1)
	if len(routes) < 100 {
		t.Fatalf("found only %d signed-in routes", len(routes))
	}
	for _, route := range routes {
		path := regexp.MustCompile(`\{[^}]+\}`).ReplaceAllString(route[2], "7d9f3a52-0000-4000-8000-000000000000")
		response := httptest.NewRecorder()
		mux.ServeHTTP(response, httptest.NewRequest(route[1], path, nil))
		if response.Code != http.StatusUnauthorized {
			t.Errorf("%s %s is shadowed by a public route (got %d)", route[1], route[2], response.Code)
		}
	}
}
