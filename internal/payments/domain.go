package payments

import (
	"context"
	"time"

	"github.com/google/uuid"
)

type Status string

const (
	StatusPending    Status = "pending"
	StatusAuthorized Status = "authorized"
	StatusSucceeded  Status = "succeeded"
	StatusFailed     Status = "failed"
	StatusCanceled   Status = "canceled"
	StatusProcessing Status = "processing"
)

const (
	EventAuthorized = "payment_intent.amount_capturable_updated"
	EventSucceeded  = "payment_intent.succeeded"
	EventFailed     = "payment_intent.payment_failed"
	EventCanceled   = "payment_intent.canceled"

	EventDisputeCreated = "charge.dispute.created"
	EventDisputeUpdated = "charge.dispute.updated"
	EventDisputeClosed  = "charge.dispute.closed"

	EventRefundCreated = "refund.created"
	EventRefundUpdated = "refund.updated"
	EventRefundFailed  = "refund.failed"
)

const (
	RefundSourceCancellation = "cancellation"
	RefundSourceReport       = "report"
	RefundSourceSettlement   = "settlement"
	refundMetadataSuffix     = "_booking_id"
	recheckBatchSize         = 50
	returnedChargePrefix     = "returned-charge-"
)

const (
	MetadataBookingID = "booking_id"
	MetadataGuestID   = "guest_id"
)

type Config struct {
	SecretKey     string
	WebhookSecret string
	Currency      string
}

type Quote struct {
	BookingID         uuid.UUID
	ListingID         uuid.UUID
	HostID            uuid.UUID
	BookingStatus     string
	Nights            int
	NightlyPriceCents int
	StayCents         int
	CleaningFeeCents  int
	StartsOn          time.Time
	TimeZone          string
	VerificationLevel string // "id_check" asks the bank for a 3-D Secure challenge
}

type Payment struct {
	ID                    uuid.UUID `json:"id"`
	BookingID             uuid.UUID `json:"booking_id"`
	GuestID               uuid.UUID `json:"guest_id"`
	HostID                uuid.UUID `json:"-"`
	StripePaymentIntentID string    `json:"stripe_payment_intent_id"`
	AmountCents           int       `json:"amount_cents"`
	GuestFeeCents         int       `json:"guest_fee_cents"`
	Currency              string    `json:"currency"`
	Status                Status    `json:"status"`
	CreatedAt             time.Time `json:"created_at"`
	UpdatedAt             time.Time `json:"updated_at"`
}

type IntentParams struct {
	AmountCents    int
	Currency       string
	BookingID      uuid.UUID
	GuestID        uuid.UUID
	IdempotencyKey string
	ManualCapture  bool
	// ChallengeCard asks the card's bank for a 3-D Secure challenge, for
	// bookings that progressive verification marked as needing the ID check.
	ChallengeCard bool
}

type Intent struct {
	ID           string
	ClientSecret string
}

type CheckoutResult struct {
	PaymentIntentID  string `json:"payment_intent_id"`
	ClientSecret     string `json:"client_secret"`
	AmountCents      int    `json:"amount_cents"`
	CleaningFeeCents int    `json:"cleaning_fee_cents,omitempty"`
	Currency         string `json:"currency"`
}

type Event struct {
	ID         string
	Type       string
	IntentID   string
	BookingID  uuid.UUID
	GuestID    uuid.UUID
	OccurredAt time.Time
	TestMode   bool
	Dispute    *Dispute
	Refund     *RefundNotice
}

type RefundNotice struct {
	ID          string
	IntentID    string
	Status      string
	Source      string
	AmountCents int
}

type UnconfirmedPayment struct {
	BookingID uuid.UUID
	GuestID   uuid.UUID
	IntentID  string
	Status    Status
}

type Dispute struct {
	ID          string
	IntentID    string
	Status      string
	Reason      string
	AmountCents int
}

type IntentCreator interface {
	CreateIntent(ctx context.Context, params IntentParams) (Intent, error)
}

type EventParser interface {
	ParseEvent(body []byte, signature string) (Event, error)
}

type Store interface {
	QuoteBooking(ctx context.Context, guestID, bookingID uuid.UUID) (Quote, error)
	ExistingPayment(ctx context.Context, guestID, bookingID uuid.UUID) (Payment, bool, error)
	CreatePayment(ctx context.Context, payment Payment) error
	ApplyOutcome(ctx context.Context, guestID uuid.UUID, intentID string, status Status, occurredAt time.Time) error
	HoldForBooking(ctx context.Context, actorID, bookingID uuid.UUID) (PaymentHold, bool, error)
	RecordDispute(ctx context.Context, dispute Dispute, occurredAt time.Time) (bool, error)
	RecordRefund(ctx context.Context, notice RefundNotice) (bool, error)
	UnconfirmedPayments(ctx context.Context, limit int) ([]UnconfirmedPayment, error)
	MarkPaymentRechecked(ctx context.Context, intentID string) error
	RefundsToCheck(ctx context.Context, limit int) ([]SentRefund, error)
	MarkRefundChecked(ctx context.Context, refundID string) error
	ChargeStranded(ctx context.Context, guestID, bookingID uuid.UUID, intentID string) (bool, error)
}

type PaymentHold struct {
	GuestID  uuid.UUID
	IntentID string
	Status   Status
}

type IntentState struct {
	Intent
	Status        Status
	AmountCents   int
	ManualCapture bool
}

type RefundReader interface {
	LookupRefund(ctx context.Context, refundID string) (RefundNotice, bool, error)
}

type SentRefund struct {
	ID       string
	IntentID string
	Source   string
}

type IntentController interface {
	Lookup(ctx context.Context, intentID string) (IntentState, bool, error)
	Capture(ctx context.Context, intentID string) (Status, error)
	Cancel(ctx context.Context, intentID string) error
	ReturnCharge(ctx context.Context, intentID string, bookingID uuid.UUID) error
}

type Publisher interface {
	Publish(userID uuid.UUID, kind string, payload any)
}

type CheckoutStarter interface {
	StartCheckout(ctx context.Context, guestID, bookingID uuid.UUID) (CheckoutResult, error)
}

type WebhookProcessor interface {
	HandleWebhook(ctx context.Context, signature string, body []byte) error
}
