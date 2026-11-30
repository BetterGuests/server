package cancellations

import (
	"testing"
	"time"
)

func TestACancelledStayAlwaysReturnsTheWholeCleaningFee(t *testing.T) {
	booking := paidBooking(checkIn.Add(-30 * 24 * time.Hour))
	booking.AmountCents, booking.CleaningFeeCents = 46001, 6000
	for name, test := range map[string]struct {
		host   bool
		now    time.Time
		refund int
	}{
		"early guest cancellation": {false, checkIn.Add(-FullRefundNotice - time.Minute), 46001},
		"late guest cancellation":  {false, checkIn.Add(-time.Hour), 26001},
		"host cancellation":        {true, checkIn.Add(-time.Hour), 46001},
	} {
		t.Run(name, func(t *testing.T) {
			actor := booking.GuestID
			if test.host {
				actor = booking.HostID
			}
			options, err := optionsFor(booking, actor, test.now)
			if err != nil || options.RefundCents != test.refund || options.CleaningFeeCents != 6000 {
				t.Fatalf("options = %+v, err = %v", options, err)
			}
		})
	}
}
