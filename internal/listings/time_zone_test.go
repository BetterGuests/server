package listings

import (
	"context"
	"testing"

	"github.com/google/uuid"
)

type timeZoneStub struct {
	zone  string
	found bool
}

func (stub timeZoneStub) ZoneAt(float64, float64) (string, bool) {
	return stub.zone, stub.found
}

func TestCreateListingSetsTheTimeZoneFromTheAddress(t *testing.T) {
	cases := map[string]struct {
		finder TimeZoneFinder
		want   string
	}{
		"address inside a supported zone": {timeZoneStub{zone: "America/Los_Angeles", found: true}, "America/Los_Angeles"},
		"address outside the supported":   {timeZoneStub{}, "America/New_York"},
		"no time zone map":                {nil, "America/New_York"},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			listing, err := NewListingService(&listingStoreStub{}).WithTimeZones(test.finder).CreateListing(context.Background(), uuid.New(), validCreateInput())
			if err != nil {
				t.Fatal(err)
			}
			if listing.TimeZone != test.want {
				t.Fatalf("time zone = %q, want %q", listing.TimeZone, test.want)
			}
		})
	}
}
