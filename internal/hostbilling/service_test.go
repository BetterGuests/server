package hostbilling

import (
	"context"
	"errors"
	"fmt"
	"testing"
	"time"

	"github.com/google/uuid"
)

type fakeStore struct {
	account *Account
	charges map[uuid.UUID]Charge
	claimed map[uuid.UUID]bool
	refunds map[uuid.UUID]bool
}

func newFakeStore() *fakeStore {
	return &fakeStore{charges: map[uuid.UUID]Charge{}, claimed: map[uuid.UUID]bool{}, refunds: map[uuid.UUID]bool{}}
}

func (store *fakeStore) expireClaims() { store.claimed = map[uuid.UUID]bool{} }

func (store *fakeStore) Account(_ context.Context, _ uuid.UUID) (Account, bool, error) {
	if store.account == nil {
		return Account{}, false, nil
	}
	return *store.account, true, nil
}

func (store *fakeStore) SaveCustomer(_ context.Context, hostID uuid.UUID, customerID string) (Account, error) {
	store.account = &Account{HostID: hostID, StripeCustomerID: customerID}
	return *store.account, nil
}

func (store *fakeStore) SaveCard(_ context.Context, _ uuid.UUID, setup CardSetup) error {
	store.account.PaymentMethodID = setup.PaymentMethodID
	store.account.Card = setup.Card
	return nil
}

func (store *fakeStore) Charge(ctx context.Context, _, bookingID uuid.UUID) (Charge, bool, error) {
	if ctx.Err() != nil {
		return Charge{}, false, ctx.Err()
	}
	charge, found := store.charges[bookingID]
	charge.Claimed = store.claimed[bookingID]
	return charge, found, nil
}

func (store *fakeStore) ClaimCharge(ctx context.Context, charge Charge) (bool, error) {
	if ctx.Err() != nil {
		return false, ctx.Err()
	}
	existing, found := store.charges[charge.BookingID]
	if found && (existing.Status != StatusFailed || existing.Attempts != charge.Attempts-1 || store.claimed[charge.BookingID]) {
		return false, nil
	}
	charge.Status = StatusFailed
	store.charges[charge.BookingID] = charge
	store.claimed[charge.BookingID] = true
	return true, nil
}

func (store *fakeStore) SettleCharge(ctx context.Context, charge Charge) (bool, error) {
	if ctx.Err() != nil {
		return false, ctx.Err()
	}
	existing := store.charges[charge.BookingID]
	if existing.Status != StatusFailed || existing.Attempts != charge.Attempts {
		return false, nil
	}
	store.charges[charge.BookingID] = charge
	delete(store.claimed, charge.BookingID)
	return true, nil
}

func (store *fakeStore) MarkReversed(_ context.Context, charge Charge) (bool, error) {
	existing := store.charges[charge.BookingID]
	if existing.Status != charge.Status || existing.PaymentIntentID != charge.PaymentIntentID {
		return false, nil
	}
	existing.Status = StatusReversed
	store.charges[charge.BookingID] = existing
	store.refunds[charge.BookingID] = true
	return true, nil
}

func (store *fakeStore) FinishRefund(_ context.Context, charge Charge) error {
	delete(store.refunds, charge.BookingID)
	return nil
}

func (store *fakeStore) DueRefunds(context.Context, int, time.Duration) ([]FailedCharge, error) {
	var due []FailedCharge
	for bookingID := range store.refunds {
		due = append(due, FailedCharge{BookingID: bookingID, HostID: store.charges[bookingID].HostID})
	}
	return due, nil
}

func (store *fakeStore) OnHold(_ context.Context, _ uuid.UUID) (bool, error) {
	for _, charge := range store.charges {
		if charge.Status == StatusFailed {
			return true, nil
		}
	}
	return false, nil
}

func (store *fakeStore) FailedCharges(_ context.Context, _ int, _ time.Duration, onlyHost uuid.UUID) ([]FailedCharge, error) {
	var failed []FailedCharge
	for _, charge := range store.charges {
		if charge.Status == StatusFailed && (onlyHost == uuid.Nil || onlyHost == charge.HostID) {
			failed = append(failed, FailedCharge{BookingID: charge.BookingID, HostID: charge.HostID})
		}
	}
	return failed, nil
}

type fakeGateway struct {
	customerID  string
	setup       CardSetup
	chargeErr   error
	charges     []string
	amounts     []int
	refunded    []string
	setupSecret string

	loseReply    bool
	findErr      error
	refundErr    error
	duringCharge func()
	taken        map[uuid.UUID]string
}

func (gateway *fakeGateway) FindFee(_ context.Context, _ Account, charge Charge) (FeeResult, bool, error) {
	intent, found := gateway.taken[charge.BookingID]
	return FeeResult{PaymentIntentID: intent}, found, gateway.findErr
}

func (gateway *fakeGateway) CreateCustomer(context.Context, uuid.UUID) (string, error) {
	return gateway.customerID, nil
}

func (gateway *fakeGateway) CreateSetupIntent(context.Context, string) (string, error) {
	return gateway.setupSecret, nil
}

func (gateway *fakeGateway) CompletedSetup(context.Context, string) (CardSetup, error) {
	return gateway.setup, nil
}

func (gateway *fakeGateway) ChargeFee(ctx context.Context, _ Account, charge Charge, key string) (FeeResult, error) {
	if ctx.Err() != nil {
		return FeeResult{}, ctx.Err()
	}
	if gateway.duringCharge != nil {
		gateway.duringCharge()
	}
	if gateway.chargeErr != nil {
		return FeeResult{}, gateway.chargeErr
	}
	gateway.charges = append(gateway.charges, key)
	gateway.amounts = append(gateway.amounts, charge.AmountCents)
	if gateway.taken == nil {
		gateway.taken = map[uuid.UUID]string{}
	}
	gateway.taken[charge.BookingID] = "pi_" + key
	if gateway.loseReply {
		return FeeResult{}, fmt.Errorf("%w: connection reset", ErrOutcomeUnknown)
	}
	return FeeResult{PaymentIntentID: "pi_" + key}, nil
}

func (gateway *fakeGateway) ChargeOnce(_ context.Context, _ Account, charge OneOffCharge, key string) (FeeResult, error) {
	if gateway.chargeErr != nil {
		return FeeResult{}, gateway.chargeErr
	}
	gateway.charges = append(gateway.charges, key)
	gateway.amounts = append(gateway.amounts, charge.AmountCents)
	return FeeResult{PaymentIntentID: "pi_" + key}, nil
}

func (gateway *fakeGateway) Refund(_ context.Context, intentID, _ string) error {
	if gateway.refundErr != nil {
		return gateway.refundErr
	}
	gateway.refunded = append(gateway.refunded, intentID)
	return nil
}

func hostWithCard(store *fakeStore) uuid.UUID {
	hostID := uuid.New()
	store.account = &Account{HostID: hostID, StripeCustomerID: "cus_1", PaymentMethodID: "pm_1"}
	return hostID
}

func TestChargeIsTenPercentPlusThirtyCents(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{}
	hostID := hostWithCard(store)
	bookingID := uuid.New()
	if err := NewService(store, gateway).Charge(context.Background(), hostID, bookingID, 40000, "usd"); err != nil {
		t.Fatal(err)
	}
	if len(gateway.amounts) != 1 || gateway.amounts[0] != 4030 {
		t.Fatalf("amounts = %v, want [4030]", gateway.amounts)
	}
	if store.charges[bookingID].Status != StatusCharged {
		t.Fatalf("status = %q", store.charges[bookingID].Status)
	}
}

func TestChargeTwiceForOneBookingChargesOnce(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{}
	hostID := hostWithCard(store)
	bookingID := uuid.New()
	service := NewService(store, gateway)
	for range 2 {
		if err := service.Charge(context.Background(), hostID, bookingID, 40000, "usd"); err != nil {
			t.Fatal(err)
		}
	}
	if len(gateway.charges) != 1 {
		t.Fatalf("charged %d times, want 1", len(gateway.charges))
	}
}

func TestFailedChargeHoldsHostAndRetryClearsIt(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{chargeErr: errors.New("card declined")}
	hostID := hostWithCard(store)
	bookingID := uuid.New()
	service := NewService(store, gateway)
	if err := service.Charge(context.Background(), hostID, bookingID, 40000, "usd"); err != nil {
		t.Fatal(err)
	}
	held, _ := service.OnHold(context.Background(), hostID)
	if !held {
		t.Fatal("host should be on hold after a failed charge")
	}
	gateway.chargeErr = nil
	if _, err := service.RetryFailed(context.Background()); err != nil {
		t.Fatal(err)
	}
	held, _ = service.OnHold(context.Background(), hostID)
	if held || store.charges[bookingID].Status != StatusCharged {
		t.Fatalf("retry did not clear the hold: %+v", store.charges[bookingID])
	}
	if store.charges[bookingID].Attempts != 2 {
		t.Fatalf("attempts = %d, want 2", store.charges[bookingID].Attempts)
	}
}

func TestChargeWithoutCardIsRecordedAsFailed(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{}
	bookingID := uuid.New()
	if err := NewService(store, gateway).Charge(context.Background(), uuid.New(), bookingID, 40000, "usd"); err != nil {
		t.Fatal(err)
	}
	if store.charges[bookingID].Status != StatusFailed || len(gateway.charges) != 0 {
		t.Fatalf("charge = %+v", store.charges[bookingID])
	}
}

func TestReverseRefundsOnceAndMarksReversed(t *testing.T) {
	store, gateway := newFakeStore(), &fakeGateway{}
	hostID := hostWithCard(store)
	bookingID := uuid.New()
	service := NewService(store, gateway)
	_ = service.Charge(context.Background(), hostID, bookingID, 40000, "usd")
	for range 2 {
		if err := service.Reverse(context.Background(), hostID, bookingID); err != nil {
			t.Fatal(err)
		}
	}
	if len(gateway.refunded) != 1 || store.charges[bookingID].Status != StatusReversed {
		t.Fatalf("refunded=%v status=%q", gateway.refunded, store.charges[bookingID].Status)
	}
}

func TestFinishCardSetupRejectsAnotherCustomersCard(t *testing.T) {
	store := newFakeStore()
	gateway := &fakeGateway{customerID: "cus_1", setup: CardSetup{CustomerID: "cus_other", PaymentMethodID: "pm_x"}}
	service := NewService(store, gateway)
	hostID := uuid.New()
	if _, err := service.StartCardSetup(context.Background(), hostID); err != nil {
		t.Fatal(err)
	}
	if _, err := service.FinishCardSetup(context.Background(), hostID, "seti_1"); !errors.Is(err, ErrSetupMismatch) {
		t.Fatalf("err = %v", err)
	}
}

func TestFinishCardSetupSavesCardAndRetriesFailedFees(t *testing.T) {
	store := newFakeStore()
	gateway := &fakeGateway{customerID: "cus_1", setup: CardSetup{CustomerID: "cus_1", PaymentMethodID: "pm_new", Card: Card{Brand: "visa", Last4: "4242"}}}
	service := NewService(store, gateway)
	hostID := uuid.New()
	if _, err := service.StartCardSetup(context.Background(), hostID); err != nil {
		t.Fatal(err)
	}
	bookingID := uuid.New()
	_ = service.Charge(context.Background(), hostID, bookingID, 40000, "usd")
	summary, err := service.FinishCardSetup(context.Background(), hostID, "seti_1")
	if err != nil {
		t.Fatal(err)
	}
	if !summary.HasCard || summary.OnHold || store.charges[bookingID].Status != StatusCharged {
		t.Fatalf("summary=%+v charge=%+v", summary, store.charges[bookingID])
	}
}
