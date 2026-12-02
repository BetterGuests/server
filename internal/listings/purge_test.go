package listings

import (
	"context"
	"testing"
)

type recordingPurgeStore struct {
	batches []int
	results []int
}

func (store *recordingPurgeStore) PurgeArchived(_ context.Context, graceDays, batch int) (int, error) {
	store.batches = append(store.batches, graceDays*1000+batch)
	next := store.results[0]
	store.results = store.results[1:]
	return next, nil
}

func TestPurgeWaitsHalfAYearByDefault(t *testing.T) {
	days, err := PurgeDaysFrom(func(string) string { return "" })
	if err != nil || days != 180 {
		t.Fatalf("default = %d, %v", days, err)
	}
}

func TestPurgeWaitCanBeSetButNotTooShort(t *testing.T) {
	days, err := PurgeDaysFrom(func(string) string { return " 90 " })
	if err != nil || days != 90 {
		t.Fatalf("90 days = %d, %v", days, err)
	}
	for _, value := range []string{"29", "0", "-5", "soon", "1.5"} {
		if _, err := PurgeDaysFrom(func(string) string { return value }); err == nil {
			t.Fatalf("%q was accepted", value)
		}
	}
}

func TestPurgeKeepsGoingWhileBatchesAreFull(t *testing.T) {
	store := &recordingPurgeStore{results: []int{purgeBatch, purgeBatch, 3}}
	total, err := NewPurgeJob(store, 180).RunOnce(context.Background())
	if err != nil || total != purgeBatch*2+3 {
		t.Fatalf("total = %d, %v", total, err)
	}
	if len(store.batches) != 3 {
		t.Fatalf("batches = %d", len(store.batches))
	}
}

func TestPurgeStopsAfterAShortBatch(t *testing.T) {
	store := &recordingPurgeStore{results: []int{2}}
	total, err := NewPurgeJob(store, 180).RunOnce(context.Background())
	if err != nil || total != 2 || len(store.batches) != 1 {
		t.Fatalf("total = %d, batches = %d, %v", total, len(store.batches), err)
	}
}
