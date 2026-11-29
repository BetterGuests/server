package notifications

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
)

type bookingStub struct {
	details BookingDetails
	err     error
}

func (stub bookingStub) EmailBooking(context.Context, uuid.UUID, uuid.UUID) (BookingDetails, bool, error) {
	return stub.details, stub.err == nil, stub.err
}

func sampleBooking() BookingDetails {
	return BookingDetails{
		ListingID: uuid.New(), ListingTitle: "Castro Studio", City: "San Francisco", Region: "CA",
		AddressLine1: "650 Castro St", PostalCode: "94114",
		StartsOn: time.Date(2026, 10, 24, 0, 0, 0, 0, time.UTC), EndsOn: time.Date(2026, 10, 27, 0, 0, 0, 0, time.UTC),
		CheckInTime: "15:00", CheckOutTime: "11:00", GuestName: "Denis", HostName: "Christian",
		Status: statusConfirmed, NightlyCents: 28000, AmountCents: 84000, Currency: usdCurrency,
		ConversationID: uuid.New(), HasPhoto: true,
	}
}

func sentEmail(t *testing.T, kind Kind, bookings BookingReader) Email {
	t.Helper()
	item := PendingEmail{NotificationID: uuid.New(), BookingID: uuid.New(), Kind: kind, Title: "You are booked", Body: "Your stay is confirmed."}
	queue := &mailQueueStub{pending: []PendingEmail{item}, attempts: map[uuid.UUID]bool{}}
	sender := &senderStub{}
	service := NewMailService(queue, sender, addressStub{}, "https://app.example.com").
		WithUnsubscribeLinks("https://api.example.com").WithBookingDetails(bookings)
	if _, err := service.SendDue(context.Background()); err != nil {
		t.Fatal(err)
	}
	return sender.sent[0]
}

func TestAConfirmedGuestEmailShowsTheTripAndTheWayThere(t *testing.T) {
	booking := sampleBooking()
	html := sentEmail(t, KindBookingConfirmed, bookingStub{details: booking}).HTML

	for _, wanted := range []string{
		"Your reservation is confirmed", "San Francisco.", "Sat, Oct 24", "After 3:00 PM", "By 11:00 AM",
		"650 Castro St", "Get directions", "$280.00 x 3 nights", "$840.00", "Message Christian",
		"https://api.example.com/api/v1/listings/" + booking.ListingID.String() + "/cover",
		"https://app.example.com/email/stamp.png",
		"https://app.example.com/email/leather.jpg",
	} {
		if !strings.Contains(html, wanted) {
			t.Errorf("email is missing %q", wanted)
		}
	}
	if strings.Contains(html, "You earn") {
		t.Error("a guest must not see the host payout")
	}
}

func TestAConfirmedHostEmailShowsTheEarningsAfterTheFee(t *testing.T) {
	booking := sampleBooking()
	booking.IsHost = true
	html := sentEmail(t, KindBookingConfirmed, bookingStub{details: booking}).HTML

	for _, wanted := range []string{"New booking confirmed! Denis arrives Oct 24.", "-$67.50", "You earn", "$772.50", "Message Denis"} {
		if !strings.Contains(html, wanted) {
			t.Errorf("email is missing %q", wanted)
		}
	}
	if strings.Contains(html, "650 Castro St") {
		t.Error("the host email has no address block")
	}
}

func TestACancelledStayIsNotShownAsConfirmedOrPaid(t *testing.T) {
	booking := sampleBooking()
	booking.Status = statusCancelled
	html := sentEmail(t, KindBookingConfirmed, bookingStub{details: booking}).HTML

	for _, unwanted := range []string{"reservation is confirmed", "650 Castro St", "Payment", "Message Christian"} {
		if strings.Contains(html, unwanted) {
			t.Errorf("email still shows %q", unwanted)
		}
	}
}

func TestAnEmailStillGoesWhenTheBookingCannotBeRead(t *testing.T) {
	email := sentEmail(t, KindBookingConfirmed, bookingStub{err: errors.New("down")})

	if !strings.Contains(email.HTML, "Your stay is confirmed.") || !strings.Contains(email.HTML, "View booking") {
		t.Fatalf("html = %q", email.HTML)
	}
}

func TestNamesAndTitlesCannotAddMarkup(t *testing.T) {
	booking := sampleBooking()
	booking.ListingTitle = `<a href="https://evil.example">Sign in</a>`
	html := sentEmail(t, KindBookingConfirmed, bookingStub{details: booking}).HTML

	if strings.Contains(html, `<a href="https://evil.example">`) {
		t.Fatal("listing title was not escaped")
	}
}

func TestANightlyPriceThatDoesNotAddUpIsNotShown(t *testing.T) {
	booking := sampleBooking()
	booking.NightlyCents = 100

	if got := nightsLabel(booking, booking.AmountCents); got != "3 nights" {
		t.Fatalf("label = %q", got)
	}
}
