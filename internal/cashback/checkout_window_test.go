package cashback

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/stays"
)

func localCheckout(t *testing.T, endsOn time.Time, zone string) time.Time {
	t.Helper()
	moment, err := stays.Moment(endsOn, "11:00", zone)
	if err != nil {
		t.Fatalf("checkout moment: %v", err)
	}
	return moment
}

func TestPhotosOpenAtTheListingsLocalCheckoutAcrossDaylightSaving(t *testing.T) {
	cases := map[string]struct {
		endsOn  time.Time
		zone    string
		wantUTC int
	}{
		"New York in summer (EDT)":            {time.Date(2026, 7, 10, 0, 0, 0, 0, time.UTC), "America/New_York", 15},
		"New York on the day DST ends":        {time.Date(2026, 11, 1, 0, 0, 0, 0, time.UTC), "America/New_York", 16},
		"New York on the day DST starts":      {time.Date(2026, 3, 8, 0, 0, 0, 0, time.UTC), "America/New_York", 15},
		"Phoenix never changes clocks":        {time.Date(2026, 7, 10, 0, 0, 0, 0, time.UTC), "America/Phoenix", 18},
		"Honolulu checks out after 18:00 UTC": {time.Date(2026, 7, 10, 0, 0, 0, 0, time.UTC), "Pacific/Honolulu", 21},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			scheduled := localCheckout(t, test.endsOn, test.zone)
			opens, closes := PhotoWindowFor(test.endsOn, Checkout{ScheduledAt: scheduled})
			if opens.Hour() != test.wantUTC || !opens.Equal(scheduled) {
				t.Fatalf("opens = %s, want %02d:00 UTC", opens, test.wantUTC)
			}
			if !closes.After(opens.Add(PhotoWindow - time.Second)) {
				t.Fatalf("closes = %s, want at least a full day after %s", closes, opens)
			}
			legacyClose := ScheduleFor(test.endsOn).PhotosCloseAt
			if closes.Before(legacyClose) {
				t.Fatalf("closes = %s, earlier than the published deadline %s", closes, legacyClose)
			}
		})
	}
}

func TestCheckingOutEarlyOpensPhotosButABogusCheckOutIsIgnored(t *testing.T) {
	early := scheduledCheckout.Add(-2 * time.Hour)
	opens, _ := PhotoWindowFor(stayEndsOn, Checkout{ScheduledAt: scheduledCheckout, CheckedOutAt: &early})
	if !opens.Equal(early) {
		t.Fatalf("opens = %s, want the guest's check-out %s", opens, early)
	}

	daysEarly := scheduledCheckout.AddDate(0, 0, -2)
	opens, _ = PhotoWindowFor(stayEndsOn, Checkout{ScheduledAt: scheduledCheckout, CheckedOutAt: &daysEarly})
	if !opens.Equal(scheduledCheckout) {
		t.Fatalf("opens = %s, want the scheduled checkout %s for a check-out outside the allowed lead time", opens, scheduledCheckout)
	}

	h := newHarness(true)
	h.store.state.Checkout.CheckedOutAt = &early
	h.at(early.Add(time.Minute))
	if _, err := h.service.RequestUpload(context.Background(), h.guestID, h.booking, "empty_fridge", "image/jpeg", 100); err != nil {
		t.Fatalf("upload after an early check-out: %v", err)
	}
	trip, err := h.service.Trip(context.Background(), h.guestID, h.booking)
	if err != nil {
		t.Fatal(err)
	}
	if trip.Photos.State != PhotosOpen || !trip.Photos.CheckedOut || !trip.CanEarn {
		t.Fatalf("photos = %+v can_earn = %v, want open after check-out", trip.Photos, trip.CanEarn)
	}
}

func TestTripTellsClientsWhetherToShowThePhotoButton(t *testing.T) {
	cases := map[string]struct {
		verified bool
		moment   time.Time
		state    BookingState
		submit   bool
		want     PhotoAccess
	}{
		"checked in, stay not over": {
			verified: true, moment: scheduledCheckout.Add(-6 * time.Hour),
			want: PhotoAccess{State: PhotosBeforeCheckout},
		},
		"after checkout": {
			verified: true, moment: scheduledCheckout.Add(time.Hour),
			want: PhotoAccess{State: PhotosOpen},
		},
		"after the window, nothing sent": {
			verified: true, moment: checkoutDay.Add(PhotoWindow + time.Hour),
			want: PhotoAccess{State: PhotosClosed},
		},
		"after the window, photos sent": {
			verified: true, moment: checkoutDay.Add(PhotoWindow + time.Hour), submit: true,
			want: PhotoAccess{State: PhotosClosed, Submitted: true},
		},
		"cancelled booking": {
			verified: true, moment: scheduledCheckout.Add(time.Hour),
			state: BookingState{BookingStatus: "cancelled", PaymentStatus: "succeeded", PaymentIntentID: "pi_1", AmountCents: 60000, EndsOn: stayEndsOn, Checkout: Checkout{ScheduledAt: scheduledCheckout}},
			want:  PhotoAccess{State: PhotosNotEligible, Reason: PhotoReasonNotPaid},
		},
		"declined request": {
			verified: true, moment: scheduledCheckout.Add(time.Hour),
			state: BookingState{BookingStatus: "declined", PaymentStatus: "", AmountCents: 60000, EndsOn: stayEndsOn, Checkout: Checkout{ScheduledAt: scheduledCheckout}},
			want:  PhotoAccess{State: PhotosNotEligible, Reason: PhotoReasonNotPaid},
		},
		"guest not verified": {
			verified: false, moment: scheduledCheckout.Add(time.Hour),
			want: PhotoAccess{State: PhotosNotEligible, Reason: PhotoReasonVerification},
		},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			h := newHarness(test.verified)
			if test.submit {
				h.at(scheduledCheckout.Add(time.Hour))
				h.submit(t, "run_dishwasher")
			}
			if test.state.BookingStatus != "" {
				h.store.state = test.state
			}
			h.at(test.moment)
			trip, err := h.service.Trip(context.Background(), h.guestID, h.booking)
			if err != nil {
				t.Fatal(err)
			}
			if trip.Photos != test.want {
				t.Fatalf("photos = %+v, want %+v", trip.Photos, test.want)
			}
			if trip.CanEarn != (test.want.State == PhotosOpen) {
				t.Fatalf("can_earn = %v with photos %s", trip.CanEarn, trip.Photos.State)
			}
			if trip.PhotosOpenAt.Before(scheduledCheckout) {
				t.Fatalf("photos_open_at = %s, before checkout %s", trip.PhotosOpenAt, scheduledCheckout)
			}
		})
	}
}

func TestCancelledBookingCannotUploadEvenAfterCheckout(t *testing.T) {
	h := newHarness(true)
	h.store.state.BookingStatus = "cancelled"
	h.at(scheduledCheckout.Add(time.Hour))
	_, err := h.service.RequestUpload(context.Background(), h.guestID, h.booking, "empty_fridge", "image/jpeg", 100)
	if !errors.Is(err, ErrBookingNotEarning) {
		t.Fatalf("upload error = %v, want %v", err, ErrBookingNotEarning)
	}
}

func TestDeviceTimeCannotOpenPhotosEarly(t *testing.T) {
	// The server clock decides. A client that sends a photo key before checkout
	// is refused even if its own clock says checkout has passed.
	h := newHarness(true)
	h.at(scheduledCheckout.Add(-time.Minute))
	_, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "run_dishwasher", h.key("run_dishwasher"))
	if !errors.Is(err, ErrPhotosBeforeCheckout) {
		t.Fatalf("submit error = %v, want %v", err, ErrPhotosBeforeCheckout)
	}
}

func TestSecondPhotoForTheSameTaskIsRefused(t *testing.T) {
	h := newHarness(true)
	h.at(scheduledCheckout.Add(time.Hour))
	h.submit(t, "run_dishwasher")
	_, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "run_dishwasher", h.key("run_dishwasher"))
	if !errors.Is(err, ErrSubmissionLocked) {
		t.Fatalf("second submit error = %v, want %v", err, ErrSubmissionLocked)
	}
}
