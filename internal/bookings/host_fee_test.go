package bookings

import (
	"context"
	"testing"

	"github.com/google/uuid"
)

type hostFeeStub struct {
	hostID     uuid.UUID
	bookingID  uuid.UUID
	baseCents  int
	currency   string
	chargeCall int
}

func (stub *hostFeeStub) Charge(_ context.Context, hostID, bookingID uuid.UUID, baseCents int, currency string) error {
	stub.hostID, stub.bookingID, stub.baseCents, stub.currency = hostID, bookingID, baseCents, currency
	stub.chargeCall++
	return nil
}

func TestApproveChargesTheHostFeeOnTheDiscountedTotal(t *testing.T) {
	service, details, _, detail := approvalFixture()
	details.detail.TotalCents = 38000
	details.detail.Currency = "usd"
	fees := &hostFeeStub{}
	service.WithHostFees(fees)

	if _, err := service.Approve(context.Background(), detail.HostID, detail.ID); err != nil {
		t.Fatal(err)
	}
	if fees.chargeCall != 1 || fees.hostID != detail.HostID || fees.bookingID != detail.ID || fees.baseCents != 38000 || fees.currency != "usd" {
		t.Fatalf("host fee charge = %+v", fees)
	}
}

func TestDeclineDoesNotChargeTheHostFee(t *testing.T) {
	service, _, _, detail := approvalFixture()
	fees := &hostFeeStub{}
	service.WithHostFees(fees)

	if _, err := service.Decline(context.Background(), detail.HostID, detail.ID, ""); err != nil {
		t.Fatal(err)
	}
	if fees.chargeCall != 0 {
		t.Fatalf("charged %d times on a decline", fees.chargeCall)
	}
}
