package timezones

import (
	"fmt"

	"github.com/ringsaturn/tzf"
)

var supportedZoneByRegionalZone = map[string]string{
	"America/New_York":               "America/New_York",
	"America/Detroit":                "America/New_York",
	"America/Kentucky/Louisville":    "America/New_York",
	"America/Kentucky/Monticello":    "America/New_York",
	"America/Indiana/Indianapolis":   "America/New_York",
	"America/Indiana/Marengo":        "America/New_York",
	"America/Indiana/Petersburg":     "America/New_York",
	"America/Indiana/Vevay":          "America/New_York",
	"America/Indiana/Vincennes":      "America/New_York",
	"America/Indiana/Winamac":        "America/New_York",
	"America/Chicago":                "America/Chicago",
	"America/Indiana/Knox":           "America/Chicago",
	"America/Indiana/Tell_City":      "America/Chicago",
	"America/Menominee":              "America/Chicago",
	"America/North_Dakota/Beulah":    "America/Chicago",
	"America/North_Dakota/Center":    "America/Chicago",
	"America/North_Dakota/New_Salem": "America/Chicago",
	"America/Denver":                 "America/Denver",
	"America/Boise":                  "America/Denver",
	"America/Phoenix":                "America/Phoenix",
	"America/Los_Angeles":            "America/Los_Angeles",
	"America/Anchorage":              "America/Anchorage",
	"America/Juneau":                 "America/Anchorage",
	"America/Metlakatla":             "America/Anchorage",
	"America/Nome":                   "America/Anchorage",
	"America/Sitka":                  "America/Anchorage",
	"America/Yakutat":                "America/Anchorage",
	"Pacific/Honolulu":               "Pacific/Honolulu",
	"America/Adak":                   "Pacific/Honolulu",
}

type TimeZoneService struct {
	finder Finder
}

func NewTimeZoneService() (*TimeZoneService, error) {
	finder, err := tzf.NewDefaultFinder()
	if err != nil {
		return nil, fmt.Errorf("load time zone map: %w", err)
	}
	return &TimeZoneService{finder: finder}, nil
}

func (service *TimeZoneService) ZoneAt(latitude, longitude float64) (string, bool) {
	zone, supported := supportedZoneByRegionalZone[service.finder.GetTimezoneName(longitude, latitude)]
	return zone, supported
}
