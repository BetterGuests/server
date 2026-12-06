package hostbilling

import (
	"context"
	"errors"
	"time"

	"github.com/google/uuid"
)

var (
	ErrSetupNotComplete = errors.New("the card was not saved, try again")
	ErrSetupMismatch    = errors.New("that card setup belongs to another account")
	ErrNoCard           = errors.New("add a card to continue")
	// ErrOutcomeUnknown means Stripe may or may not have taken the money: the
	// reply was lost, or Stripe itself failed. Never charge again on it without
	// asking Stripe first.
	ErrOutcomeUnknown = errors.New("stripe did not say whether the card was charged")
)

const (
	StatusCharged  = "charged"
	StatusFailed   = "failed"
	StatusReversed = "reversed"
)

type Card struct {
	Brand    string `json:"brand"`
	Last4    string `json:"last4"`
	ExpMonth int    `json:"exp_month"`
	ExpYear  int    `json:"exp_year"`
}

type Account struct {
	HostID           uuid.UUID
	StripeCustomerID string
	PaymentMethodID  string
	Card             Card
}

type Summary struct {
	HasCard bool  `json:"has_card"`
	Card    *Card `json:"card,omitempty"`
	OnHold  bool  `json:"on_hold"`
}

type SetupSession struct {
	ClientSecret string `json:"client_secret"`
}

type Charge struct {
	BookingID       uuid.UUID
	HostID          uuid.UUID
	BaseCents       int
	AmountCents     int
	Currency        string
	Status          string
	PaymentIntentID string
	FailureReason   string
	Attempts        int
	Claimed         bool // a worker may be charging the card right now
	CreatedAt       time.Time
	UpdatedAt       time.Time
}

type FailedCharge struct {
	BookingID uuid.UUID
	HostID    uuid.UUID
}

type CardSetup struct {
	CustomerID      string
	PaymentMethodID string
	Card            Card
}

type FeeResult struct {
	PaymentIntentID string
}

type OneOffCharge struct {
	HostID      uuid.UUID
	AmountCents int
	Currency    string
	Description string
	Reference   string
}

type Gateway interface {
	ChargeOnce(ctx context.Context, account Account, charge OneOffCharge, idempotencyKey string) (FeeResult, error)
	CreateCustomer(ctx context.Context, hostID uuid.UUID) (string, error)
	CreateSetupIntent(ctx context.Context, customerID string) (clientSecret string, err error)
	CompletedSetup(ctx context.Context, setupIntentID string) (CardSetup, error)
	ChargeFee(ctx context.Context, account Account, charge Charge, idempotencyKey string) (FeeResult, error)
	// FindFee asks Stripe whether this booking's fee was already taken.
	FindFee(ctx context.Context, account Account, charge Charge) (FeeResult, bool, error)
	Refund(ctx context.Context, paymentIntentID, idempotencyKey string) error
}

type Store interface {
	Account(ctx context.Context, hostID uuid.UUID) (Account, bool, error)
	SaveCustomer(ctx context.Context, hostID uuid.UUID, customerID string) (Account, error)
	SaveCard(ctx context.Context, hostID uuid.UUID, setup CardSetup) error
	Charge(ctx context.Context, hostID, bookingID uuid.UUID) (Charge, bool, error)
	// ClaimCharge records attempt charge.Attempts before any money moves. It
	// returns false when another worker holds the booking or it needs no fee.
	ClaimCharge(ctx context.Context, charge Charge) (bool, error)
	// SettleCharge stores how a claimed attempt ended. It returns false when the
	// fee was reversed in the meantime.
	SettleCharge(ctx context.Context, charge Charge) (bool, error)
	// MarkReversed records that the fee is owed back. It returns false when the
	// charge changed since it was read.
	MarkReversed(ctx context.Context, charge Charge) (bool, error)
	FinishRefund(ctx context.Context, charge Charge) error
	DueRefunds(ctx context.Context, limit int, minAge time.Duration) ([]FailedCharge, error)
	OnHold(ctx context.Context, hostID uuid.UUID) (bool, error)
	FailedCharges(ctx context.Context, limit int, minAge time.Duration, onlyHost uuid.UUID) ([]FailedCharge, error)
}
