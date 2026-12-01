package main

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/searchassist"
)

func TestFeaturesAndTheSearchRouteFollowTheSmartSearchToggle(t *testing.T) {
	cases := map[string]struct {
		handler  *searchassist.HTTPHandler
		features string
		status   int
	}{
		"off": {nil, `{"smart_search":false}`, http.StatusNotFound},
		"on":  {searchassist.NewHTTPHandler(nil), `{"smart_search":true}`, http.StatusBadRequest},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			deps := routeDeps{searchAssist: test.handler}
			mux := http.NewServeMux()
			deps.mountFeatures(mux)
			deps.mountSearchAssist(mux)

			listed := httptest.NewRecorder()
			mux.ServeHTTP(listed, httptest.NewRequest(http.MethodGet, "/api/v1/features", nil))
			if got := strings.TrimSpace(listed.Body.String()); got != test.features {
				t.Errorf("features = %s, want %s", got, test.features)
			}
			searched := httptest.NewRecorder()
			mux.ServeHTTP(searched, httptest.NewRequest(http.MethodPost, "/api/v1/search/interpret", strings.NewReader("junk")))
			if searched.Code != test.status {
				t.Errorf("search status = %d, want %d", searched.Code, test.status)
			}
		})
	}
}
