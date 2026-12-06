package hostbilling

import (
	"context"
	"errors"
	"testing"

	"github.com/google/uuid"
)

// A lost reply is the dangerous case: Stripe took the money but the server
// never heard back. None of these may end with the host paying twice or paying
// for a cancelled stay.

func TestAChargeWhoseReplyWasLostIsNotTakenAgain(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{loseReply: true}
	hostID, bookingID := hostWithCard(store), uuid.New()
	service := NewService(store, gateway)
	_ = service.Charge(context.Background(), hostID, bookingID, 40000, "usd")
	gateway.loseReply = false
	store.expireClaims()
	if _, err := service.RetryFailed(context.Background()); err != nil {
		t.Fatal(err)
	}
	if len(gateway.charges) != 1 {
		t.Fatalf("host was charged %d times: %v", len(gateway.charges), gateway.charges)
	}
	if got := store.charges[bookingID]; got.Status != StatusCharged || got.PaymentIntentID == "" {
		t.Fatalf("charge = %+v", got)
	}
}

func TestAStartedChargeAlwaysFinishes(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{}
	hostID, bookingID := hostWithCard(store), uuid.New()
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if err := NewService(store, gateway).Charge(ctx, hostID, bookingID, 40000, "usd"); err != nil {
		t.Fatal(err)
	}
	if store.charges[bookingID].Status != StatusCharged {
		t.Fatalf("charge = %+v", store.charges[bookingID])
	}
}

func TestACancellationDuringAChargeGivesTheMoneyBack(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{}
	hostID, bookingID := hostWithCard(store), uuid.New()
	service := NewService(store, gateway)
	gateway.duringCharge = func() {
		if err := service.Reverse(context.Background(), hostID, bookingID); err != nil {
			t.Error(err)
		}
	}
	if err := service.Charge(context.Background(), hostID, bookingID, 40000, "usd"); err != nil {
		t.Fatal(err)
	}
	if len(gateway.refunded) == 0 || store.charges[bookingID].Status != StatusReversed {
		t.Fatalf("refunded=%v charge=%+v", gateway.refunded, store.charges[bookingID])
	}
}

func TestCancellingAfterALostReplyGivesTheMoneyBack(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{loseReply: true}
	hostID, bookingID := hostWithCard(store), uuid.New()
	service := NewService(store, gateway)
	_ = service.Charge(context.Background(), hostID, bookingID, 40000, "usd")
	if err := service.Reverse(context.Background(), hostID, bookingID); err != nil {
		t.Fatal(err)
	}
	if len(gateway.refunded) != 1 || store.charges[bookingID].Status != StatusReversed {
		t.Fatalf("refunded=%v charge=%+v", gateway.refunded, store.charges[bookingID])
	}
}

func TestARetryDuringAChargeDoesNotChargeAgain(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{}
	hostID, bookingID := hostWithCard(store), uuid.New()
	service := NewService(store, gateway)
	gateway.duringCharge = func() {
		gateway.duringCharge = nil
		service.retryHost(context.Background(), hostID)
	}
	if err := service.Charge(context.Background(), hostID, bookingID, 40000, "usd"); err != nil {
		t.Fatal(err)
	}
	if len(gateway.charges) != 1 {
		t.Fatalf("host was charged %d times: %v", len(gateway.charges), gateway.charges)
	}
}

func TestNoNewChargeWhileStripeCannotSayWhatHappened(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{chargeErr: errors.New("card declined")}
	hostID, bookingID := hostWithCard(store), uuid.New()
	service := NewService(store, gateway)
	_ = service.Charge(context.Background(), hostID, bookingID, 40000, "usd")
	gateway.chargeErr, gateway.findErr = nil, errors.New("stripe is down")
	_, _ = service.RetryFailed(context.Background())
	if len(gateway.charges) != 0 || store.charges[bookingID].Status != StatusFailed {
		t.Fatalf("charges=%v charge=%+v", gateway.charges, store.charges[bookingID])
	}
}

func TestAFailedRefundIsTriedAgainUntilItWorks(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{refundErr: errors.New("stripe is down")}
	hostID, bookingID := hostWithCard(store), uuid.New()
	service := NewService(store, gateway)
	_ = service.Charge(context.Background(), hostID, bookingID, 40000, "usd")
	if err := service.Reverse(context.Background(), hostID, bookingID); err == nil {
		t.Fatal("a failed refund was reported as done")
	}
	if held, _ := service.OnHold(context.Background(), hostID); held {
		t.Fatal("a refund we owe put the host on hold")
	}
	gateway.refundErr = nil
	for range 2 {
		if _, err := service.RetryRefunds(context.Background()); err != nil {
			t.Fatal(err)
		}
	}
	if len(gateway.refunded) != 1 {
		t.Fatalf("refunded %v, want once", gateway.refunded)
	}
}

func TestACrashDuringACancelledChargeIsStillRefunded(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{}
	hostID, bookingID := hostWithCard(store), uuid.New()
	service := NewService(store, gateway)
	claim := Charge{BookingID: bookingID, HostID: hostID, AmountCents: 4030, Currency: "usd", Attempts: 1}
	if claimed, err := store.ClaimCharge(context.Background(), claim); err != nil || !claimed {
		t.Fatal(claimed, err)
	}
	if err := service.Reverse(context.Background(), hostID, bookingID); err != nil {
		t.Fatal(err)
	}
	// Stripe takes the money after the cancellation looked, and the server dies.
	gateway.taken = map[uuid.UUID]string{bookingID: "pi_late"}
	if _, err := service.RetryRefunds(context.Background()); err != nil {
		t.Fatal(err)
	}
	if len(gateway.refunded) != 1 || gateway.refunded[0] != "pi_late" {
		t.Fatalf("refunded = %v", gateway.refunded)
	}
}
