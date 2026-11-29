package accountdeletion

import (
	"context"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/cancellations"
	"github.com/google/uuid"
)

type Reason string

const (
	ReasonPaymentOpen  Reason = "payment_open"
	ReasonRefundFailed Reason = "refund_failed"
	ReasonPayoutOwed   Reason = "payout_owed"
)

const (
	closureBatch    = 50
	closureInterval = 10 * time.Minute
	blockedCode     = "account_deletion_blocked"
)

type Blocker struct {
	Reason       Reason    `json:"reason"`
	BookingID    uuid.UUID `json:"booking_id"`
	ListingTitle string    `json:"listing_title"`
}

type Preview struct {
	Allowed           bool      `json:"allowed"`
	Blockers          []Blocker `json:"blockers"`
	HostedStaysToVoid int       `json:"hosted_stays_to_cancel"`
	TripsAhead        int       `json:"trips_ahead"`
}

type SignIn struct {
	CanDelete bool
	Emails    []string
}

type Closure struct {
	AccountID   uuid.UUID
	ClerkUserID string
}

type hostedStay struct {
	bookingID   uuid.UUID
	refundCents int
}

type plan struct {
	preview Preview
	cancel  []hostedStay
}

type Store interface {
	ClerkUserID(ctx context.Context, accountID uuid.UUID) (string, error)
	Blockers(ctx context.Context, accountID uuid.UUID) ([]Blocker, error)
	HostedStaysAhead(ctx context.Context, accountID uuid.UUID) ([]uuid.UUID, error)
	TripsAhead(ctx context.Context, accountID uuid.UUID) (int, error)
	DeleteData(ctx context.Context, accountID uuid.UUID, emails []string) error
	RemoveFinishedStayData(ctx context.Context) error
	Closures(ctx context.Context, limit int) ([]Closure, error)
	MarkSignInRemoved(ctx context.Context, accountID uuid.UUID) error
}

type SignIns interface {
	SignIn(ctx context.Context, clerkUserID string) (SignIn, error)
	RemoveSignIn(ctx context.Context, clerkUserID string) error
}

type Canceller interface {
	Options(ctx context.Context, actorID, bookingID uuid.UUID) (cancellations.Options, error)
	Cancel(ctx context.Context, actorID, bookingID uuid.UUID, expectedRefundCents int) (cancellations.Options, error)
}

type Payouts interface {
	CanBePaid(ctx context.Context, hostID uuid.UUID) (bool, error)
}

type IDData interface {
	DeleteIDData(ctx context.Context, accountID uuid.UUID) error
}

type Disconnector interface {
	Disconnect(accountID uuid.UUID)
}

type Dependencies struct {
	Store        Store
	SignIns      SignIns
	Canceller    Canceller
	Payouts      Payouts
	IDData       IDData
	Disconnector Disconnector
}

type Deleter interface {
	Preview(ctx context.Context, accountID uuid.UUID) (Preview, error)
	Delete(ctx context.Context, accountID uuid.UUID) (Preview, error)
}
