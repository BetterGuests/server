package timezones

import "testing"

func TestZoneAtGivesTheSupportedZoneForAnAddress(t *testing.T) {
	service, err := NewTimeZoneService()
	if err != nil {
		t.Fatal(err)
	}
	cases := []struct {
		place               string
		latitude, longitude float64
		want                string
	}{
		{"Santa Monica", 34.0119, -118.4965, "America/Los_Angeles"},
		{"New York", 40.7128, -74.0060, "America/New_York"},
		{"Detroit", 42.3314, -83.0458, "America/New_York"},
		{"Indianapolis", 39.7684, -86.1581, "America/New_York"},
		{"Chicago", 41.8781, -87.6298, "America/Chicago"},
		{"Pensacola in the Florida panhandle", 30.4213, -87.2169, "America/Chicago"},
		{"Denver", 39.7392, -104.9903, "America/Denver"},
		{"El Paso in west Texas", 31.7619, -106.4850, "America/Denver"},
		{"Boise", 43.6150, -116.2023, "America/Denver"},
		{"Window Rock on Navajo daylight time", 35.6806, -109.0526, "America/Denver"},
		{"Phoenix", 33.4484, -112.0740, "America/Phoenix"},
		{"Juneau", 58.3019, -134.4197, "America/Anchorage"},
		{"Honolulu", 21.3069, -157.8583, "Pacific/Honolulu"},
	}
	for _, test := range cases {
		t.Run(test.place, func(t *testing.T) {
			zone, found := service.ZoneAt(test.latitude, test.longitude)
			if !found || zone != test.want {
				t.Fatalf("zone = %q, found = %v, want %q", zone, found, test.want)
			}
		})
	}
}

func TestZoneAtKnowsNothingOutsideTheUS(t *testing.T) {
	service, err := NewTimeZoneService()
	if err != nil {
		t.Fatal(err)
	}
	for place, point := range map[string][2]float64{"London": {51.5072, -0.1276}, "Toronto": {43.6532, -79.3832}, "open ocean": {0, 0}} {
		if zone, found := service.ZoneAt(point[0], point[1]); found {
			t.Errorf("%s gave %q", place, zone)
		}
	}
}
