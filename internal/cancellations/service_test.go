package cancellations

import (
	"context"
	"errors"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
)

var checkIn = time.Date(2026, 12, 20, 23, 0, 0, 0, time.UTC)

func confirmedBooking() Booking {
	return Booking{
		BookingID: uuid.New(), GuestID: uuid.New(), HostID: uuid.New(), Status: statusConfirmed,
		StartsOn: time.Date(2026, 12, 20, 0, 0, 0, 0, time.UTC), CheckInTime: "16:00", TimeZone: "America/Phoenix",
	}
}

func TestEitherSideCanCancelAConfirmedStayOnlyBeforeCheckIn(t *testing.T) {
	booking := confirmedBooking()
	for name, actor := range map[string]uuid.UUID{"guest": booking.GuestID, "host": booking.HostID} {
		before, err := optionsFor(booking, actor, checkIn.Add(-time.Second))
		if err != nil || !before.CanCancel {
			t.Fatalf("%s before check-in: %+v %v", name, before, err)
		}
		after, err := optionsFor(booking, actor, checkIn)
		if err != nil || after.CanCancel {
			t.Fatalf("%s at check-in: %+v %v", name, after, err)
		}
	}
}

func TestARequestCannotBeCancelledHere(t *testing.T) {
	booking := confirmedBooking()
	booking.Status = "requested"
	options, err := optionsFor(booking, booking.GuestID, checkIn.Add(-time.Hour))
	if err != nil || options.CanCancel {
		t.Fatalf("options = %+v %v", options, err)
	}
}

func TestProblemsCanBeReportedForADayAfterCheckIn(t *testing.T) {
	booking := confirmedBooking()
	for name, test := range map[string]struct {
		now  time.Time
		open bool
	}{
		"before check-in": {checkIn.Add(-time.Second), false},
		"at check-in":     {checkIn, true},
		"last minute":     {checkIn.Add(ReportWindow - time.Second), true},
		"a day later":     {checkIn.Add(ReportWindow), false},
	} {
		t.Run(name, func(t *testing.T) {
			options, err := optionsFor(booking, booking.GuestID, test.now)
			if err != nil || options.CanReport != test.open {
				t.Fatalf("options = %+v %v", options, err)
			}
		})
	}
}

type storeStub struct {
	Store
	booking   Booking
	cancelled []Cancellation
	expired   []ExpiredRequest
	expireErr error
}

func (stub *storeStub) Booking(context.Context, uuid.UUID, uuid.UUID) (Booking, error) {
	return stub.booking, nil
}

func (stub *storeStub) Cancel(_ context.Context, _ uuid.UUID, cancellation Cancellation, _ time.Time) error {
	stub.cancelled = append(stub.cancelled, cancellation)
	return nil
}

func (stub *storeStub) ExpiredRequests(context.Context, int) ([]ExpiredRequest, error) {
	return stub.expired, nil
}

func (stub *storeStub) Expire(context.Context, ExpiredRequest) error {
	return stub.expireErr
}

type silent struct{}

func (silent) Publish(uuid.UUID, string, any) {}

type feeLog struct{ reversed []uuid.UUID }

func (log *feeLog) Reverse(_ context.Context, _, bookingID uuid.UUID) error {
	log.reversed = append(log.reversed, bookingID)
	return nil
}

func TestACancellationIsRecordedAndReversesTheHostFee(t *testing.T) {
	booking := confirmedBooking()
	store := &storeStub{booking: booking}
	fees := &feeLog{}
	service := NewCancellationService(store, silent{}).WithHostFees(fees)
	service.now = func() time.Time { return checkIn.Add(-48 * time.Hour) }

	if _, err := service.Cancel(context.Background(), booking.GuestID, booking.BookingID); err != nil {
		t.Fatal(err)
	}
	if len(store.cancelled) != 1 || store.cancelled[0].CancelledBy != ByGuest {
		t.Fatalf("cancelled = %+v", store.cancelled)
	}
	if len(fees.reversed) != 1 || fees.reversed[0] != booking.BookingID {
		t.Fatalf("fee reversals = %v", fees.reversed)
	}
}

func TestACancellationAfterCheckInIsRefused(t *testing.T) {
	booking := confirmedBooking()
	service := NewCancellationService(&storeStub{booking: booking}, silent{})
	service.now = func() time.Time { return checkIn.Add(time.Hour) }

	if _, err := service.Cancel(context.Background(), booking.GuestID, booking.BookingID); !errors.Is(err, ErrNotCancellable) {
		t.Fatalf("error = %v", err)
	}
}

func TestAHostCancellationIsRecordedAsByHost(t *testing.T) {
	booking := confirmedBooking()
	store := &storeStub{booking: booking}
	service := NewCancellationService(store, silent{})
	service.now = func() time.Time { return checkIn.Add(-time.Hour) }

	if _, err := service.Cancel(context.Background(), booking.HostID, booking.BookingID); err != nil {
		t.Fatal(err)
	}
	if store.cancelled[0].CancelledBy != ByHost {
		t.Fatalf("cancelled by %q", store.cancelled[0].CancelledBy)
	}
}

func TestUnansweredRequestsExpire(t *testing.T) {
	store := &storeStub{expired: []ExpiredRequest{{BookingID: uuid.New(), GuestID: uuid.New()}}}
	expired, err := NewCancellationService(store, silent{}).ExpireRequests(context.Background())
	if err != nil || expired != 1 {
		t.Fatalf("expired = %d, error = %v", expired, err)
	}
}

func TestPopularCitiesTrimLowercaseAndDropRepeats(t *testing.T) {
	got := PopularCities([]string{" Phoenix ", "phoenix", "", "  ", "Tempe", strings.Repeat("a", maxPopularCityRunes+1)})
	if want := []string{"phoenix", "tempe"}; !slices.Equal(got, want) {
		t.Fatalf("cities = %v, want %v", got, want)
	}
}

func TestPopularCitiesStopAtTheCap(t *testing.T) {
	many := make([]string, maxPopularCities+5)
	for index := range many {
		many[index] = uuid.NewString()
	}
	if got := PopularCities(many); len(got) != maxPopularCities {
		t.Fatalf("kept %d cities, want %d", len(got), maxPopularCities)
	}
}
