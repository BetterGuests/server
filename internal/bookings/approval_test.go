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

type detailStub struct {
	detail        Detail
	decideErr     error
	cancelErr     error
	decidedTo     Status
	decidedReason string
	cancelled     bool
	getErr        error
	guestList     []Detail
	hostList      []Detail
	listActors    []uuid.UUID

	overlapping []Detail
}

func (stub *detailStub) ListOverlapping(context.Context, uuid.UUID, time.Time, time.Time) ([]Detail, error) {
	return stub.overlapping, nil
}

func (stub *detailStub) Get(context.Context, uuid.UUID, uuid.UUID) (Detail, error) {
	return stub.detail, stub.getErr
}

func (stub *detailStub) ListForGuest(_ context.Context, guestID uuid.UUID) ([]Detail, error) {
	stub.listActors = append(stub.listActors, guestID)
	return stub.guestList, nil
}

func (stub *detailStub) ListForHost(_ context.Context, hostID uuid.UUID) ([]Detail, error) {
	stub.listActors = append(stub.listActors, hostID)
	return stub.hostList, nil
}

func (stub *detailStub) ListRequestsForHost(_ context.Context, hostID uuid.UUID) ([]Detail, error) {
	stub.listActors = append(stub.listActors, hostID)
	return stub.hostList, nil
}

func (stub *detailStub) Decide(_ context.Context, _, _ uuid.UUID, next Status, reason string, _ time.Time) error {
	if stub.decideErr == nil {
		stub.decidedReason = reason
		stub.decidedTo = next
		stub.detail.Status = next
	}
	return stub.decideErr
}

func (stub *detailStub) CancelByGuest(context.Context, uuid.UUID, uuid.UUID) error {
	if stub.cancelErr == nil {
		stub.cancelled = true
		stub.detail.Status = StatusCancelled
	}
	return stub.cancelErr
}

type publishedEvent struct {
	userID  uuid.UUID
	kind    string
	payload any
}

type publisherStub struct{ events []publishedEvent }

func (stub *publisherStub) Publish(userID uuid.UUID, kind string, payload any) {
	stub.events = append(stub.events, publishedEvent{userID: userID, kind: kind, payload: payload})
}

func approvalFixture() (*BookingService, *detailStub, *publisherStub, Detail) {
	detail := Detail{
		Booking: Booking{ID: uuid.New(), GuestID: uuid.New(), Status: StatusRequested, StartsOn: time.Now().AddDate(0, 0, 7)},
		HostID:  uuid.New(),
		Role:    RoleHost,
	}
	details := &detailStub{detail: detail}
	publisher := &publisherStub{}
	service := newTestService(&storeStub{}).WithDetails(details).WithPublisher(publisher)
	return service, details, publisher, detail
}

func TestApproveConfirmsTheRequestAndTellsTheGuest(t *testing.T) {
	service, details, publisher, detail := approvalFixture()

	approved, err := service.Approve(context.Background(), detail.HostID, detail.ID)
	if err != nil {
		t.Fatal(err)
	}
	if details.decidedTo != StatusConfirmed || approved.Status != StatusConfirmed {
		t.Fatalf("approve stored %q and returned %q, want %q", details.decidedTo, approved.Status, StatusConfirmed)
	}
	if len(publisher.events) != 1 || publisher.events[0].userID != detail.GuestID || publisher.events[0].kind != BookingEventKind {
		t.Fatalf("expected one booking event for the guest, got %+v", publisher.events)
	}
}

func TestDeclineTellsTheGuest(t *testing.T) {
	service, details, publisher, detail := approvalFixture()

	if _, err := service.Decline(context.Background(), detail.HostID, detail.ID, ""); err != nil {
		t.Fatal(err)
	}
	if details.decidedTo != StatusDeclined {
		t.Fatalf("decline stored %q", details.decidedTo)
	}
	event, ok := publisher.events[0].payload.(BookingEvent)
	if !ok || event.Status != StatusDeclined || event.BookingID != detail.ID {
		t.Fatalf("unexpected event payload %+v", publisher.events[0].payload)
	}
}

func TestDeclineKeepsTheTrimmedReason(t *testing.T) {
	service, details, _, detail := approvalFixture()

	if _, err := service.Decline(context.Background(), detail.HostID, detail.ID, "  Away that week.\n"); err != nil {
		t.Fatal(err)
	}
	if details.decidedReason != "Away that week." {
		t.Fatalf("decline stored reason %q", details.decidedReason)
	}
}

func TestDeclineRefusesAnOverlongReason(t *testing.T) {
	service, details, publisher, detail := approvalFixture()

	_, err := service.Decline(context.Background(), detail.HostID, detail.ID, strings.Repeat("é", MaxDeclineReasonLength+1))
	if !errors.Is(err, ErrDeclineReasonTooLong) {
		t.Fatalf("expected ErrDeclineReasonTooLong, got %v", err)
	}
	if details.decidedTo != "" || len(publisher.events) != 0 {
		t.Fatalf("an overlong reason must change nothing, stored %q", details.decidedTo)
	}
}

func TestDecisionOnAnAlreadyDecidedBookingPublishesNothing(t *testing.T) {
	service, details, publisher, detail := approvalFixture()
	details.decideErr = ErrNotAwaitingApproval

	_, err := service.Approve(context.Background(), detail.HostID, detail.ID)
	if !errors.Is(err, ErrNotAwaitingApproval) {
		t.Fatalf("expected ErrNotAwaitingApproval, got %v", err)
	}
	if len(publisher.events) != 0 {
		t.Fatalf("a rejected decision must not notify anyone, got %+v", publisher.events)
	}
}

func TestCancelTellsTheHost(t *testing.T) {
	service, details, publisher, detail := approvalFixture()

	cancelled, err := service.Cancel(context.Background(), detail.GuestID, detail.ID)
	if err != nil {
		t.Fatal(err)
	}
	if !details.cancelled || cancelled.Status != StatusCancelled {
		t.Fatalf("cancel did not apply: %+v", cancelled)
	}
	if len(publisher.events) != 1 || publisher.events[0].userID != detail.HostID {
		t.Fatalf("expected one event for the host, got %+v", publisher.events)
	}
}

type readerStub struct{ *detailStub }

type responderStub struct {
	err    error
	detail Detail
}

func (stub responderStub) Approve(context.Context, uuid.UUID, uuid.UUID) (Detail, error) {
	return stub.detail, stub.err
}

func (stub responderStub) Decline(context.Context, uuid.UUID, uuid.UUID, string) (Detail, error) {
	return stub.detail, stub.err
}

func (stub responderStub) Cancel(context.Context, uuid.UUID, uuid.UUID) (Detail, error) {
	return stub.detail, stub.err
}

func bookingRequest(method, id string, authenticated bool) *http.Request {
	request := httptest.NewRequest(method, "/api/v1/bookings/"+id, nil)
	request.SetPathValue("booking_id", id)
	if authenticated {
		request = request.WithContext(accounts.WithUserID(request.Context(), uuid.New()))
	}
	return request
}

func TestApproveRouteStatusCodes(t *testing.T) {
	tests := []struct {
		name          string
		id            string
		authenticated bool
		err           error
		want          int
	}{
		{"approved", uuid.NewString(), true, nil, http.StatusOK},
		{"not signed in", uuid.NewString(), false, nil, http.StatusUnauthorized},
		{"bad id", "nope", true, nil, http.StatusBadRequest},
		{"unknown booking", uuid.NewString(), true, ErrBookingNotFound, http.StatusNotFound},
		{"already decided", uuid.NewString(), true, ErrNotAwaitingApproval, http.StatusConflict},
		{"unexpected failure", uuid.NewString(), true, errors.New("boom"), http.StatusInternalServerError},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			handler := NewHTTPHandler(creatorStub{}).WithResponder(responderStub{err: test.err})
			response := httptest.NewRecorder()

			handler.ApproveBooking(response, bookingRequest(http.MethodPost, test.id, test.authenticated))

			if response.Code != test.want {
				t.Fatalf("status = %d, want %d: %s", response.Code, test.want, response.Body.String())
			}
		})
	}
}

func TestCancelRouteReportsUncancellableBookingAsConflict(t *testing.T) {
	handler := NewHTTPHandler(creatorStub{}).WithResponder(responderStub{err: ErrNotCancellable})
	response := httptest.NewRecorder()

	handler.CancelBooking(response, bookingRequest(http.MethodPost, uuid.NewString(), true))

	if response.Code != http.StatusConflict {
		t.Fatalf("status = %d, want 409", response.Code)
	}
}

func TestListRoutesReturnAnEmptyArrayNotNull(t *testing.T) {
	handler := NewHTTPHandler(creatorStub{}).WithReader(readerStub{&detailStub{}})

	for name, serve := range map[string]http.HandlerFunc{
		"guest":         handler.ListMyBookings,
		"host":          handler.ListHostRequests,
		"host bookings": handler.ListHostBookings,
	} {
		response := httptest.NewRecorder()
		serve(response, bookingRequest(http.MethodGet, "", true))
		if response.Code != http.StatusOK {
			t.Fatalf("%s list status = %d", name, response.Code)
		}
		if body := response.Body.String(); body != "{\"bookings\":[]}\n" {
			t.Fatalf("%s list body = %q", name, body)
		}
	}
}

func TestGetBookingMapsMissingToNotFound(t *testing.T) {
	handler := NewHTTPHandler(creatorStub{}).WithReader(readerStub{&detailStub{getErr: ErrBookingNotFound}})
	response := httptest.NewRecorder()

	handler.GetBooking(response, bookingRequest(http.MethodGet, uuid.NewString(), true))

	if response.Code != http.StatusNotFound {
		t.Fatalf("status = %d, want 404", response.Code)
	}
}

func TestApproveConfirmsTheRequest(t *testing.T) {
	service, details, _, detail := approvalFixture()

	if _, err := service.Approve(context.Background(), detail.HostID, detail.ID); err != nil {
		t.Fatal(err)
	}
	if details.decidedTo != StatusConfirmed {
		t.Fatalf("decided = %q", details.decidedTo)
	}
}

type calendarSyncStub struct {
	listings []uuid.UUID
	err      error
}

func (stub *calendarSyncStub) SyncListing(_ context.Context, _, listingID uuid.UUID) error {
	stub.listings = append(stub.listings, listingID)
	return stub.err
}

func TestApproveRereadsTheListingCalendarsFirst(t *testing.T) {
	service, details, _, detail := approvalFixture()
	calendars := &calendarSyncStub{err: errors.New("calendar unreachable")}
	service.WithCalendars(calendars)

	if _, err := service.Approve(context.Background(), detail.HostID, detail.ID); err != nil {
		t.Fatal(err)
	}
	if len(calendars.listings) != 1 || calendars.listings[0] != detail.ListingID || details.decidedTo != StatusConfirmed {
		t.Fatalf("synced %v, decided %q", calendars.listings, details.decidedTo)
	}
}

func TestApproveRefusesAHostWithoutACurrentID(t *testing.T) {
	service, details, _, detail := approvalFixture()
	service.WithVerification(verificationStub{current: false})

	_, err := service.Approve(context.Background(), detail.HostID, detail.ID)

	if !errors.Is(err, ErrHostIDRequired) || details.decidedTo != "" {
		t.Fatalf("error = %v, decided = %q", err, details.decidedTo)
	}
}

func TestApproveByANonHostIsNotFound(t *testing.T) {
	service, details, _, detail := approvalFixture()
	details.detail.Role = RoleGuest

	if _, err := service.Approve(context.Background(), detail.GuestID, detail.ID); !errors.Is(err, ErrBookingNotFound) {
		t.Fatalf("expected ErrBookingNotFound, got %v", err)
	}
}

func TestApproveRefusesAStayWhoseCheckInDateHasPassed(t *testing.T) {
	service, details, _, detail := approvalFixture()
	details.detail.StartsOn = time.Date(2026, 5, 20, 0, 0, 0, 0, time.UTC)

	if _, err := service.Approve(context.Background(), detail.HostID, detail.ID); !errors.Is(err, ErrStayAlreadyStarted) {
		t.Fatalf("want already started, got %v", err)
	}
	if details.decidedTo != "" {
		t.Fatal("a past stay was approved")
	}
}

func TestApproveGivesALateSameDayRequestOneHourPastTheListingsMidnight(t *testing.T) {
	tests := []struct {
		name    string
		now     time.Time
		wantErr bool
	}{
		{name: "half an hour after midnight", now: time.Date(2026, 6, 11, 7, 30, 0, 0, time.UTC)},
		{name: "an hour after midnight", now: time.Date(2026, 6, 11, 8, 0, 0, 0, time.UTC), wantErr: true},
	}

	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			service, details, _, detail := approvalFixture()
			service.now = func() time.Time { return test.now }
			details.detail.StartsOn = time.Date(2026, 6, 10, 0, 0, 0, 0, time.UTC)
			details.detail.ListingTimeZone = "America/Los_Angeles"

			_, err := service.Approve(context.Background(), detail.HostID, detail.ID)

			if errors.Is(err, ErrStayAlreadyStarted) != test.wantErr || (!test.wantErr && err != nil) {
				t.Fatalf("error = %v, want refused %v", err, test.wantErr)
			}
		})
	}
}

type suspendedGuests map[uuid.UUID]bool

func (banned suspendedGuests) IsBanned(_ context.Context, accountID uuid.UUID) (bool, error) {
	return banned[accountID], nil
}

func TestARequestFromABannedGuestCannotBeApprovedEvenOnARetry(t *testing.T) {
	for _, status := range []Status{StatusRequested, StatusConfirmed} {
		service, details, publisher, detail := approvalFixture()
		details.detail.Status = status
		service.WithBans(suspendedGuests{detail.GuestID: true})

		_, err := service.Approve(context.Background(), detail.HostID, detail.ID)
		if !errors.Is(err, ErrGuestBanned) || details.decidedTo != "" || len(publisher.events) != 0 {
			t.Fatalf("%s: err=%v decided=%q events=%d", status, err, details.decidedTo, len(publisher.events))
		}
	}
}
