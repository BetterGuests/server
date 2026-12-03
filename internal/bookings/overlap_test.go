package bookings

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

type overlapHarness struct {
	service *BookingService
	store   *storeStub
	details *detailStub
	guestID uuid.UUID
	input   CreateBookingInput
}

func newOverlapHarness(others ...Detail) overlapHarness {
	store, details := &storeStub{}, &detailStub{}
	guestID := uuid.New()
	starts := time.Now().UTC().AddDate(0, 0, 20)
	for index := range others {
		others[index].ID = uuid.New()
		others[index].GuestID = guestID
	}
	details.overlapping = others
	if len(others) > 0 {
		details.detail = others[0]
	}
	return overlapHarness{
		service: newTestService(store).WithDetails(details),
		store:   store, details: details, guestID: guestID,
		input: CreateBookingInput{ListingID: uuid.New(), StartsOn: starts, EndsOn: starts.AddDate(0, 0, 3)},
	}
}

func trip(status Status) Detail {
	return Detail{Booking: Booking{Status: status}}
}

func TestASecondTripOnTheSameDatesIsRefusedAndNamesTheFirst(t *testing.T) {
	for name, other := range map[string]Detail{
		"waiting for a host": trip(StatusRequested),
		"confirmed":          trip(StatusConfirmed),
	} {
		t.Run(name, func(t *testing.T) {
			h := newOverlapHarness(other)
			_, err := h.service.CreateBooking(context.Background(), h.guestID, h.input)
			var overlap *TripOverlapError
			if !errors.As(err, &overlap) || !errors.Is(err, ErrTripOverlaps) || overlap.Trip.ID != h.details.overlapping[0].ID {
				t.Fatalf("error = %v", err)
			}
			if h.store.created.GuestID != uuid.Nil || h.details.cancelled {
				t.Fatal("nothing may be created or cancelled while a trip overlaps")
			}
		})
	}
}

func TestTripOverlapIsAConflictTheWebCanRecognise(t *testing.T) {
	handler := NewHTTPHandler(overlapCreator{})
	body := `{"listing_id":"` + uuid.NewString() + `","starts_on":"2027-01-01","ends_on":"2027-01-03"}`
	request := httptest.NewRequest(http.MethodPost, "/api/v1/bookings", strings.NewReader(body))
	request = request.WithContext(accounts.WithUserID(request.Context(), uuid.New()))
	response := httptest.NewRecorder()
	handler.CreateBooking(response, request)
	if response.Code != http.StatusConflict || !strings.Contains(response.Body.String(), `"code":"trip_overlap"`) {
		t.Fatalf("response = %d %s", response.Code, response.Body)
	}
}

type overlapCreator struct{}

func (overlapCreator) CreateBooking(context.Context, uuid.UUID, CreateBookingInput) (Booking, error) {
	return Booking{}, &TripOverlapError{}
}
