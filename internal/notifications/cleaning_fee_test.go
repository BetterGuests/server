package notifications

import (
	"strings"
	"testing"
)

func TestConfirmedEmailsShowTheCleaningFeeAndStillAddUp(t *testing.T) {
	for name, test := range map[string]struct {
		host   bool
		wanted []string
	}{
		"guest": {false, []string{"$280.00 x 3 nights", "$840.00", "Cleaning fee", "$60.00", "$900.00", "Get the cleaning fee back"}},
		"host":  {true, []string{"$280.00 x 3 nights", "$900.00", "-$60.00", "-$67.50", "You earn at least", "$772.50", "You keep the rest"}},
	} {
		t.Run(name, func(t *testing.T) {
			booking := sampleBooking()
			booking.IsHost = test.host
			booking.CleaningFeeCents = 6000
			booking.AmountCents = 90000
			html := sentEmail(t, KindBookingConfirmed, bookingStub{details: booking}).HTML
			for _, wanted := range test.wanted {
				if !strings.Contains(html, wanted) {
					t.Errorf("email is missing %q", wanted)
				}
			}
		})
	}
}
