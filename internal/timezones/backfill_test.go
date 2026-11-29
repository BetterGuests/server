package timezones

import (
	"context"
	"testing"

	"github.com/google/uuid"
)

type locatorStub map[float64]string

func (stub locatorStub) ZoneAt(latitude, _ float64) (string, bool) {
	zone, found := stub[latitude]
	return zone, found
}

type backfillStoreStub struct {
	listings []ListingZone
	moved    []Move
}

func (stub *backfillStoreStub) ListingsOnZone(context.Context, string) ([]ListingZone, error) {
	return stub.listings, nil
}

func (stub *backfillStoreStub) MoveListings(_ context.Context, _ string, moves []Move) ([]uuid.UUID, error) {
	stub.moved = moves
	changed := make([]uuid.UUID, len(moves))
	for index, move := range moves {
		changed[index] = move.ID
	}
	return changed, nil
}

func backfillFixture() (*TimeZoneBackfillService, *backfillStoreStub) {
	store := &backfillStoreStub{listings: []ListingZone{
		{ID: uuid.New(), Latitude: 1},
		{ID: uuid.New(), Latitude: 1, HasArrivalGuide: true},
		{ID: uuid.New(), Latitude: 2},
		{ID: uuid.New(), Latitude: 3},
	}}
	return NewTimeZoneBackfillService(locatorStub{1: "America/Los_Angeles", 2: "America/New_York"}, store), store
}

func TestPreviewSortsListingsAndWritesNothing(t *testing.T) {
	service, store := backfillFixture()

	report, err := service.Preview(context.Background())
	if err != nil {
		t.Fatal(err)
	}

	if report.Checked != 4 || len(report.Ready) != 1 || len(report.HostMustCheck) != 1 || len(report.Unsupported) != 1 {
		t.Fatalf("report = %+v", report)
	}
	if store.moved != nil || report.Changed != nil {
		t.Fatalf("preview wrote %+v", store.moved)
	}
}

func TestApplyLeavesListingsWhoseHostSavedAGuide(t *testing.T) {
	service, store := backfillFixture()

	report, err := service.Apply(context.Background())
	if err != nil {
		t.Fatal(err)
	}

	if len(store.moved) != 1 || store.moved[0].ID != store.listings[0].ID || len(report.Changed) != 1 {
		t.Fatalf("moved = %+v, changed = %v", store.moved, report.Changed)
	}
}
