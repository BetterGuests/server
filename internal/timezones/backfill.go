package timezones

import (
	"context"

	"github.com/BetterGuests/BetterGuests-Server/internal/stays"
)

type TimeZoneBackfillService struct {
	locator Locator
	store   BackfillStore
}

func NewTimeZoneBackfillService(locator Locator, store BackfillStore) *TimeZoneBackfillService {
	return &TimeZoneBackfillService{locator: locator, store: store}
}

func (service *TimeZoneBackfillService) Preview(ctx context.Context) (BackfillReport, error) {
	listings, err := service.store.ListingsOnZone(ctx, stays.DefaultTimeZone)
	if err != nil {
		return BackfillReport{}, err
	}
	report := BackfillReport{Checked: len(listings)}
	for _, listing := range listings {
		zone, supported := service.locator.ZoneAt(listing.Latitude, listing.Longitude)
		switch {
		case !supported:
			report.Unsupported = append(report.Unsupported, listing)
		case zone == stays.DefaultTimeZone:
		case listing.HasArrivalGuide:
			report.HostMustCheck = append(report.HostMustCheck, Move{ListingZone: listing, Zone: zone})
		default:
			report.Ready = append(report.Ready, Move{ListingZone: listing, Zone: zone})
		}
	}
	return report, nil
}

func (service *TimeZoneBackfillService) Apply(ctx context.Context) (BackfillReport, error) {
	report, err := service.Preview(ctx)
	if err != nil || len(report.Ready) == 0 {
		return report, err
	}
	report.Changed, err = service.store.MoveListings(ctx, stays.DefaultTimeZone, report.Ready)
	return report, err
}
