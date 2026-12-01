package bookings

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/stays"
	"github.com/google/uuid"
)

type storeStub struct {
	created       Booking
	err           error
	timeZone      string
	zoneErr       error
	minimumNights int
	unpaid        int
}

func (stub *storeStub) ListingRules(_ context.Context, _ string, _ uuid.UUID, _ time.Time) (ListingRules, error) {
	return ListingRules{TimeZone: stub.timeZone, MinimumNights: stub.minimumNights, UnpaidRequests: stub.unpaid}, stub.zoneErr
}

func (stub *storeStub) Create(_ context.Context, _ string, booking Booking) error {
	stub.created = booking
	return stub.err
}

func newTestService(store BookingStore) *BookingService {
	service := NewBookingService(store)
	service.now = func() time.Time { return time.Date(2026, 6, 1, 0, 0, 0, 0, time.UTC) }
	service.newID = func() uuid.UUID { return uuid.Nil }
	return service
}

func TestCreateBookingValidation(t *testing.T) {
	tests := []struct {
		name      string
		listingID uuid.UUID
		startsOn  time.Time
		endsOn    time.Time
		wantErr   bool
	}{
		{
			name: "valid range", listingID: uuid.New(),
			startsOn: time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC),
			endsOn:   time.Date(2026, 6, 15, 0, 0, 0, 0, time.UTC),
		},
		{
			name: "missing listing", listingID: uuid.Nil,
			startsOn: time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC),
			endsOn:   time.Date(2026, 6, 15, 0, 0, 0, 0, time.UTC),
			wantErr:  true,
		},
		{
			name: "ends before starts", listingID: uuid.New(),
			startsOn: time.Date(2026, 6, 15, 0, 0, 0, 0, time.UTC),
			endsOn:   time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC),
			wantErr:  true,
		},
		{
			name: "same day", listingID: uuid.New(),
			startsOn: time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC),
			endsOn:   time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC),
			wantErr:  true,
		},
		{
			name: "starts in the past", listingID: uuid.New(),
			startsOn: time.Date(2026, 5, 1, 0, 0, 0, 0, time.UTC),
			endsOn:   time.Date(2026, 5, 5, 0, 0, 0, 0, time.UTC),
			wantErr:  true,
		},
		{
			name: "exceeds max stay", listingID: uuid.New(),
			startsOn: time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC),
			endsOn:   time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC).Add(stays.MaxNights * 25 * time.Hour),
			wantErr:  true,
		},
	}

	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			store := &storeStub{}
			service := newTestService(store)

			_, err := service.CreateBooking(context.Background(), uuid.New(), CreateBookingInput{
				ListingID: test.listingID, StartsOn: test.startsOn, EndsOn: test.endsOn,
			})
			if test.wantErr {
				if !errors.Is(err, ErrInvalidBooking) {
					t.Fatalf("expected ErrInvalidBooking, got %v", err)
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
		})
	}
}

func TestCreateBookingAcceptsTodayUntilTheListingsOwnDayEnds(t *testing.T) {
	june10 := time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC)
	tests := []struct {
		name     string
		timeZone string
		now      time.Time
		wantErr  bool
	}{
		{name: "Pacific evening after UTC midnight", timeZone: "America/Los_Angeles", now: time.Date(2026, 6, 11, 3, 0, 0, 0, time.UTC)},
		{name: "Pacific last minute", timeZone: "America/Los_Angeles", now: time.Date(2026, 6, 11, 6, 59, 0, 0, time.UTC)},
		{name: "Pacific midnight", timeZone: "America/Los_Angeles", now: time.Date(2026, 6, 11, 7, 0, 0, 0, time.UTC), wantErr: true},
		{name: "Eastern after midnight while the west is still on the date", timeZone: "America/New_York", now: time.Date(2026, 6, 11, 4, 30, 0, 0, time.UTC), wantErr: true},
		{name: "Hawaii late evening", timeZone: "Pacific/Honolulu", now: time.Date(2026, 6, 11, 9, 0, 0, 0, time.UTC)},
	}

	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			service := newTestService(&storeStub{timeZone: test.timeZone})
			service.now = func() time.Time { return test.now }

			_, err := service.CreateBooking(context.Background(), uuid.New(), CreateBookingInput{
				ListingID: uuid.New(), StartsOn: june10, EndsOn: june10.AddDate(0, 0, 1),
			})
			if test.wantErr {
				if !errors.Is(err, ErrInvalidBooking) {
					t.Fatalf("expected ErrInvalidBooking, got %v", err)
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
		})
	}
}

func TestCreateBookingStopsWhenTheListingCannotBeRead(t *testing.T) {
	store := &storeStub{zoneErr: ErrListingPaused}

	_, err := newTestService(store).CreateBooking(context.Background(), uuid.New(), CreateBookingInput{
		ListingID: uuid.New(), StartsOn: time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC), EndsOn: time.Date(2026, 6, 11, 0, 0, 0, 0, time.UTC),
	})

	if !errors.Is(err, ErrListingPaused) || store.created.ListingID != uuid.Nil {
		t.Fatalf("error = %v, created = %+v", err, store.created)
	}
}

func TestCreateBookingSetsGuestAndRequestedStatus(t *testing.T) {
	store := &storeStub{}
	service := newTestService(store)
	guestID := uuid.New()
	listingID := uuid.New()

	created, err := service.CreateBooking(context.Background(), guestID, CreateBookingInput{
		ListingID: listingID,
		StartsOn:  time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC),
		EndsOn:    time.Date(2026, 6, 15, 0, 0, 0, 0, time.UTC),
	})
	if err != nil {
		t.Fatal(err)
	}
	if created.GuestID != guestID || created.ListingID != listingID {
		t.Fatalf("unexpected booking: %+v", created)
	}
	if created.Status != StatusRequested {
		t.Fatalf("expected status %q, got %q", StatusRequested, created.Status)
	}
	if store.created.ID != created.ID {
		t.Fatalf("store received unexpected booking: %+v", store.created)
	}
}

func TestCreateBookingReturnsStoreError(t *testing.T) {
	want := errors.New("database unavailable")
	service := newTestService(&storeStub{err: want})

	_, err := service.CreateBooking(context.Background(), uuid.New(), CreateBookingInput{
		ListingID: uuid.New(),
		StartsOn:  time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC),
		EndsOn:    time.Date(2026, 6, 15, 0, 0, 0, 0, time.UTC),
	})
	if !errors.Is(err, want) {
		t.Fatalf("expected store error, got %v", err)
	}
}

func TestCreateBookingPropagatesOverlapError(t *testing.T) {
	service := newTestService(&storeStub{err: ErrBookingOverlaps})

	_, err := service.CreateBooking(context.Background(), uuid.New(), CreateBookingInput{
		ListingID: uuid.New(),
		StartsOn:  time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC),
		EndsOn:    time.Date(2026, 6, 15, 0, 0, 0, 0, time.UTC),
	})
	if !errors.Is(err, ErrBookingOverlaps) {
		t.Fatalf("expected ErrBookingOverlaps, got %v", err)
	}
}

type verificationStub struct {
	id      uuid.UUID
	current bool
	err     error
}

func (stub verificationStub) CurrentVerificationID(context.Context, uuid.UUID) (uuid.UUID, bool, error) {
	return stub.id, stub.current, stub.err
}

func futureStay() CreateBookingInput {
	return CreateBookingInput{
		ListingID: uuid.New(),
		StartsOn:  time.Date(2026, 7, 1, 0, 0, 0, 0, time.UTC),
		EndsOn:    time.Date(2026, 7, 4, 0, 0, 0, 0, time.UTC),
	}
}

func TestCreateBookingAttachesCurrentVerification(t *testing.T) {
	store := &storeStub{}
	verificationID := uuid.New()
	service := newTestService(store).WithVerification(verificationStub{id: verificationID, current: true})

	created, err := service.CreateBooking(context.Background(), uuid.New(), futureStay())
	if err != nil {
		t.Fatal(err)
	}
	if created.VerificationID == nil || *created.VerificationID != verificationID {
		t.Fatalf("verification id = %v, want %s", created.VerificationID, verificationID)
	}
	if store.created.VerificationID == nil || *store.created.VerificationID != verificationID {
		t.Fatal("stored booking is missing the verification id")
	}
}

func TestCreateBookingRequiresCurrentVerification(t *testing.T) {
	store := &storeStub{}
	service := newTestService(store).WithVerification(verificationStub{current: false})

	_, err := service.CreateBooking(context.Background(), uuid.New(), futureStay())
	if !errors.Is(err, ErrVerificationRequired) {
		t.Fatalf("expected ErrVerificationRequired, got %v", err)
	}
	if store.created.ID != uuid.Nil || store.created.GuestID != uuid.Nil {
		t.Fatal("nothing may be stored without a current verification")
	}
}

func TestCreateBookingSurfacesVerificationLookupFailure(t *testing.T) {
	lookupErr := errors.New("boom")
	service := newTestService(&storeStub{}).WithVerification(verificationStub{err: lookupErr})

	_, err := service.CreateBooking(context.Background(), uuid.New(), futureStay())
	if !errors.Is(err, lookupErr) || errors.Is(err, ErrVerificationRequired) {
		t.Fatalf("expected the lookup error, got %v", err)
	}
}

func TestAStayShorterThanTheHostAllowsIsRefused(t *testing.T) {
	checkIn := time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC)
	for nights, wantRefused := range map[int]bool{2: true, 3: false, 4: false} {
		store := &storeStub{minimumNights: 3}
		_, err := newTestService(store).CreateBooking(context.Background(), uuid.New(), CreateBookingInput{
			ListingID: uuid.New(), StartsOn: checkIn, EndsOn: checkIn.AddDate(0, 0, nights),
		})
		if errors.Is(err, ErrStayTooShort) != wantRefused || (!wantRefused && err != nil) {
			t.Errorf("%d nights: error %v", nights, err)
		}
	}
}

func TestABookingCannotHoldDatesFarAheadOrStackUnpaidRequests(t *testing.T) {
	today := time.Date(2026, 6, 1, 0, 0, 0, 0, time.UTC)
	request := func(daysAhead, unpaid int) error {
		store := &storeStub{timeZone: "UTC", unpaid: unpaid}
		starts := today.AddDate(0, 0, daysAhead)
		input := CreateBookingInput{ListingID: uuid.New(), StartsOn: starts, EndsOn: starts.AddDate(0, 0, 2)}
		input, err := validateCreateInput(input)
		if err != nil {
			t.Fatal(err)
		}
		return newTestService(store).refuseAgainstListingRules(context.Background(), uuid.New(), input)
	}
	if err := request(MaxDaysAhead, MaxUnpaidRequests-1); err != nil {
		t.Errorf("the furthest allowed date with room for one more request: %v", err)
	}
	if err := request(MaxDaysAhead+1, 0); !errors.Is(err, ErrInvalidBooking) {
		t.Errorf("too far ahead: %v", err)
	}
	if err := request(10, MaxUnpaidRequests); !errors.Is(err, ErrTooManyUnpaidRequests) {
		t.Errorf("too many unpaid requests: %v", err)
	}
}
