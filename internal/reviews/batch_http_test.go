package reviews

import (
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"

	"github.com/google/uuid"
)

func batchRequest(ids ...string) *http.Request {
	query := url.Values{"listing_id": ids}
	return httptest.NewRequest(http.MethodGet, "/api/v1/reviews?"+query.Encode(), nil)
}

func TestReviewsForListingsHTTP(t *testing.T) {
	handler := NewHTTPHandler(nil, NewReviewService(&listingReviewsStub{}))
	many := make([]string, maxBatchListings+1)
	for i := range many {
		many[i] = uuid.NewString()
	}
	cases := map[string]struct {
		request *http.Request
		want    int
	}{
		"a few listings":             {batchRequest(uuid.NewString(), uuid.NewString()), http.StatusOK},
		"no listings":                {batchRequest(), http.StatusOK},
		"a malformed listing id":     {batchRequest("1 OR 1=1"), http.StatusBadRequest},
		"more listings than allowed": {batchRequest(many...), http.StatusBadRequest},
	}
	for name, tc := range cases {
		response := httptest.NewRecorder()
		handler.ReviewsForListings(response, tc.request)
		if response.Code != tc.want {
			t.Errorf("%s: got %d, want %d", name, response.Code, tc.want)
		}
		if tc.want == http.StatusOK && !strings.Contains(response.Body.String(), `"reviews":[]`) {
			t.Errorf("%s: body %s", name, response.Body.String())
		}
	}
}
