package calendars

import (
	"errors"
	"testing"
	"time"
)

func TestHostBlocksNeedRealFutureDates(t *testing.T) {
	service := NewCalendarService(nil, nil)
	service.now = func() time.Time { return day("2027-01-10").Add(20 * time.Hour) }

	if _, err := service.hostRange("2027-01-10", "2027-01-12"); err != nil {
		t.Fatalf("expected today to be blockable, got %v", err)
	}
	for name, dates := range map[string][2]string{
		"past":      {"2027-01-01", "2027-01-03"},
		"reversed":  {"2027-02-05", "2027-02-01"},
		"no nights": {"2027-02-05", "2027-02-05"},
		"too far":   {"2030-01-01", "2030-01-03"},
		"not dates": {"soon", "later"},
	} {
		if _, err := service.hostRange(dates[0], dates[1]); !errors.Is(err, ErrInvalidDates) {
			t.Errorf("%s: expected ErrInvalidDates, got %v", name, err)
		}
	}
}
