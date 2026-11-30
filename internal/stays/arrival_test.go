package stays

import (
	"testing"
	"time"
)

func TestArrivalDetailsWaitUntilFreeCancellationIsOver(t *testing.T) {
	checkIn := time.Date(2027, 1, 10, 22, 0, 0, 0, time.UTC)
	ago := func(before time.Duration) *time.Time { at := checkIn.Add(-before); return &at }
	for name, test := range map[string]struct {
		approvedAt *time.Time
		opens      time.Time
	}{
		"booked long ago":                {ago(30 * 24 * time.Hour), checkIn.Add(-ArrivalLeadTime)},
		"never recorded":                 {nil, checkIn.Add(-ArrivalLeadTime)},
		"booked the day before":          {ago(24 * time.Hour), checkIn.Add(-20 * time.Hour)},
		"grace ends exactly as reveal":   {ago(52 * time.Hour), checkIn.Add(-ArrivalLeadTime)},
		"booked an hour before check-in": {ago(time.Hour), checkIn},
		"approved after check-in time":   {ago(-time.Hour), checkIn},
	} {
		if got := ArrivalOpensAt(checkIn, test.approvedAt); !got.Equal(test.opens) {
			t.Errorf("%s: opens %v, want %v", name, got, test.opens)
		}
	}
}
