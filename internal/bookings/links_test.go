package bookings

import (
	"context"
	"errors"
	"testing"

	"github.com/google/uuid"
)

type linkStub struct{ linked bool }

func (stub linkStub) LinkedToBan(context.Context, uuid.UUID) (bool, error) { return stub.linked, nil }

func TestAGuestLinkedToABannedAccountIsRefusedVaguelyAtApproval(t *testing.T) {
	service, details, publisher, detail := approvalFixture()
	service.WithLinkCheck(linkStub{linked: true})
	_, err := service.Approve(context.Background(), detail.HostID, detail.ID)
	if !errors.Is(err, ErrBookingRefused) || errors.Is(err, ErrGuestBanned) {
		t.Fatalf("err = %v, want a vague refusal, never 'suspended'", err)
	}
	if details.decidedTo != "" || len(publisher.events) != 0 {
		t.Fatal("a refused booking was decided or announced")
	}
}

func TestAnUnlinkedGuestIsApprovedAsBefore(t *testing.T) {
	service, details, _, detail := approvalFixture()
	service.WithLinkCheck(linkStub{})
	if _, err := service.Approve(context.Background(), detail.HostID, detail.ID); err != nil || details.decidedTo != StatusConfirmed {
		t.Fatalf("err = %v, decided %q", err, details.decidedTo)
	}
}
