package settlements

import (
	"context"
	"time"

	"github.com/google/uuid"
)

type Status string

const (
	StatusProcessing   Status = "processing"
	StatusAwaitingHost Status = "awaiting_host"
	StatusBlocked      Status = "blocked"
	StatusSettled      Status = "settled"
)

const MetadataBookingID = "settlement_booking_id"

const (
	payoutCurrency  = "usd"
	activityMonths  = 12
	maxRecentShown  = 8
	activityMonth   = "2006-01"
	payoutsPageSize = 100
)

type PayoutState string

const (
	PayoutPending   PayoutState = "pending"
	PayoutInTransit PayoutState = "in_transit"
	PayoutPaid      PayoutState = "paid"
	PayoutFailed    PayoutState = "failed"
	PayoutCanceled  PayoutState = "canceled"
)

const (
	maxListedBlocked       = 100
	maxResolutionNoteRunes = 500
	maxRequestBodyBytes    = 4 << 10
)

type Config struct {
	Enabled   bool
	StartsOn  time.Time
	Interval  time.Duration
	BatchSize int
	WebURL    string
}

type Settlement struct {
	ID             uuid.UUID
	BookingID      uuid.UUID
	GuestID        uuid.UUID
	HostID         uuid.UUID
	FeeCents       int
	CashbackCents  int
	RefundDueCents int
	PayoutCents    int
	RefundID       string
	TransferID     string
	Status         Status
	Reason         string
}

type Due struct {
	BookingID          uuid.UUID
	GuestID            uuid.UUID
	HostID             uuid.UUID
	PaymentIntentID    string
	AmountCents        int
	GuestFeeCents      int
	Currency           string
	AcceptedTaskKeys   []string
	ChorePlan          []byte
	CleaningFeeCents   int
	EarlierRefundCents int
	AdjustmentCents    int
	HostAccountID      string
	RefundReturned     bool
	Saved              *Settlement
}

type FailedRefund struct {
	ID           string    `json:"id"`
	ListingTitle string    `json:"listing_title"`
	GuestName    string    `json:"guest_name"`
	AmountCents  int       `json:"amount_cents"`
	Currency     string    `json:"currency"`
	FailedAt     time.Time `json:"failed_at"`
	CanResolve   bool      `json:"can_resolve"`
}

type Charge struct {
	ID                    string
	CapturedCents         int
	RefundedCents         int
	Disputed              bool
	SettlementRefundID    string
	SettlementRefundCents int
	SettlementRefundDead  bool
}

type RefundRequest struct {
	BookingID       uuid.UUID
	PaymentIntentID string
	AmountCents     int
}

type TransferRequest struct {
	BookingID   uuid.UUID
	ChargeID    string
	Destination string
	AmountCents int
	Currency    string
}

type Report struct {
	Due     int
	Settled int
	Waiting int
	Blocked int
	Failed  int
}

type PayoutStatus struct {
	HasAccount    bool `json:"has_account"`
	Ready         bool `json:"ready"`
	FeePercent    int  `json:"fee_percent"`
	FeeFixedCents int  `json:"fee_fixed_cents"`
}

type BankPayout struct {
	ID          string      `json:"id"`
	AmountCents int         `json:"amount_cents"`
	ArrivesOn   string      `json:"arrives_on"`
	Status      PayoutState `json:"status"`
}

type PayoutSchedule struct {
	Interval    string   `json:"interval"`
	WeeklyDays  []string `json:"weekly_days"`
	MonthlyDays []int    `json:"monthly_days"`
}

type Bank struct {
	Name  string `json:"name"`
	Last4 string `json:"last4"`
}

type HostMoney struct {
	AvailableCents int
	ClearingCents  int
	Payouts        []BankPayout
	Schedule       PayoutSchedule
	Bank           *Bank
}

type StayState string

const (
	StayInReview StayState = "in_review"
	StaySending  StayState = "sending"
	StayOnHold   StayState = "on_hold"

	StayUpcoming      StayState = "upcoming"
	StayAwaitingSetup StayState = "awaiting_setup"
	StaySent          StayState = "sent"
)

type UnsentStay struct {
	Due          Due
	ListingTitle string
	EndsOn       time.Time
	Held         bool
}

type PendingStay struct {
	BookingID    uuid.UUID `json:"booking_id"`
	ListingTitle string    `json:"listing_title"`
	EndsOn       string    `json:"ends_on"`
	ReviewEndsOn string    `json:"review_ends_on"`
	PayoutCents  int       `json:"payout_cents"`
	State        StayState `json:"state"`
}

type HostStay struct {
	UnsentStay
	Sent bool
}

type StayPayout struct {
	BookingID        uuid.UUID `json:"booking_id"`
	Currency         string    `json:"currency"`
	State            StayState `json:"state"`
	ReviewEndsOn     string    `json:"review_ends_on"`
	StayCents        int       `json:"stay_cents"`
	CleaningFeeCents int       `json:"cleaning_fee_cents,omitempty"`
	RefundedCents    int       `json:"refunded_cents"`
	FeeCents         int       `json:"fee_cents"`
	CashbackCents    int       `json:"cashback_cents"`
	PayoutCents      int       `json:"payout_cents"`
}

type StayReader interface {
	UnsentStays(ctx context.Context, hostID uuid.UUID, earliestEndsOn, latestEndsOn time.Time) ([]UnsentStay, error)
	HostStay(ctx context.Context, hostID, bookingID uuid.UUID) (HostStay, bool, error)
	EarnedStays(ctx context.Context, hostID uuid.UUID, earliestEndsOn, latestEndsOn time.Time) ([]HostStay, error)
}

type StayPayoutReader interface {
	StayPayout(ctx context.Context, hostID, bookingID uuid.UUID) (*StayPayout, error)
}

type MonthSent struct {
	Month     string `json:"month"`
	SentCents int    `json:"sent_cents"`
}

type MonthEarned struct {
	Month         string `json:"month"`
	RevenueCents  int    `json:"revenue_cents"`
	FeeCents      int    `json:"fee_cents"`
	CashbackCents int    `json:"cashback_cents"`
	EarnedCents   int    `json:"earned_cents"`
}

type PayoutActivity struct {
	HasAccount     bool           `json:"has_account"`
	Currency       string         `json:"currency"`
	AvailableCents int            `json:"available_cents"`
	ClearingCents  int            `json:"clearing_cents"`
	OnTheWayCents  int            `json:"on_the_way_cents"`
	SentCents      int            `json:"sent_cents"`
	StaysCents     int            `json:"stays_cents"`
	Stays          []PendingStay  `json:"stays"`
	Months         []MonthSent    `json:"months"`
	Earnings       []MonthEarned  `json:"earnings"`
	Recent         []BankPayout   `json:"recent"`
	Schedule       PayoutSchedule `json:"schedule"`
	Bank           *Bank          `json:"bank"`
}

type MoneyReader interface {
	Money(ctx context.Context, accountID string, arrivingSince time.Time) (HostMoney, error)
}

type ActivityReader interface {
	Activity(ctx context.Context, hostID uuid.UUID) (PayoutActivity, error)
}

type BlockedSettlement struct {
	BookingID     uuid.UUID `json:"booking_id"`
	ListingTitle  string    `json:"listing_title"`
	HostName      string    `json:"host_name"`
	EndsOn        string    `json:"ends_on"`
	PayoutCents   int       `json:"payout_cents"`
	CashbackCents int       `json:"cashback_cents"`
	Currency      string    `json:"currency"`
	Reason        string    `json:"reason"`
	BlockedAt     time.Time `json:"blocked_at"`
	CanRetry      bool      `json:"can_retry"`
}

type PaymentDispute struct {
	ID              string `json:"id"`
	ListingTitle    string `json:"listing_title"`
	HostName        string `json:"host_name"`
	Status          string `json:"status"`
	Reason          string `json:"reason"`
	AmountCents     int    `json:"amount_cents"`
	Currency        string `json:"currency"`
	TransferID      string `json:"-"`
	PaidOutCents    int    `json:"paid_out_cents"`
	ReversibleCents int    `json:"reversible_cents"`
	ReversedCents   int    `json:"reversed_cents"`
	CanReverse      bool   `json:"can_reverse"`
}

type ReversalRequest struct {
	DisputeID   string
	TransferID  string
	AmountCents int
}

type Reverser interface {
	Reverse(ctx context.Context, request ReversalRequest) (string, error)
}

type ReviewStore interface {
	ListFailedRefunds(ctx context.Context, adminID uuid.UUID, limit int) ([]FailedRefund, error)
	ResolveFailedRefund(ctx context.Context, adminID uuid.UUID, refundID, note string) (bool, error)
	ListDisputes(ctx context.Context, adminID uuid.UUID, onlyDispute string, limit int) ([]PaymentDispute, error)
	RecordReversal(ctx context.Context, adminID uuid.UUID, disputeID, reversalID string, cents int) (bool, error)
	IsAdmin(ctx context.Context, accountID uuid.UUID) (bool, error)
	ListBlocked(ctx context.Context, adminID uuid.UUID, limit int) ([]BlockedSettlement, error)
	Retry(ctx context.Context, adminID, bookingID uuid.UUID) (bool, error)
}

type BlockedReviewer interface {
	FailedRefunds(ctx context.Context, adminID uuid.UUID) ([]FailedRefund, error)
	ResolveFailedRefund(ctx context.Context, adminID uuid.UUID, refundID, note string) error
	Disputes(ctx context.Context, adminID uuid.UUID) ([]PaymentDispute, error)
	Reverse(ctx context.Context, adminID uuid.UUID, disputeID string) error
	Blocked(ctx context.Context, adminID uuid.UUID) ([]BlockedSettlement, error)
	Retry(ctx context.Context, adminID, bookingID uuid.UUID) error
}

type Store interface {
	ListDue(ctx context.Context, earliestEndsOn, latestEndsOn time.Time, batchSize int) ([]Due, error)
	Save(ctx context.Context, settlement Settlement) error
}

type Gateway interface {
	Charge(ctx context.Context, paymentIntentID string, bookingID uuid.UUID) (Charge, error)
	Refund(ctx context.Context, request RefundRequest) (string, error)
	FindTransfer(ctx context.Context, bookingID uuid.UUID) (string, bool, error)
	Transfer(ctx context.Context, request TransferRequest) (string, error)
	TransfersActive(ctx context.Context, accountID string) (bool, error)
}

type AccountStore interface {
	HostAccount(ctx context.Context, hostID uuid.UUID) (string, bool, error)
	SaveHostAccount(ctx context.Context, hostID uuid.UUID, accountID string) (string, error)
}

type Onboarder interface {
	CreateAccount(ctx context.Context, hostID uuid.UUID, contactEmail string) (string, error)
	OnboardingLink(ctx context.Context, accountID, returnURL, refreshURL string) (string, error)
	TransfersActive(ctx context.Context, accountID string) (bool, error)
}

type ContactEmails interface {
	VerifiedEmail(ctx context.Context, accountID uuid.UUID) (string, error)
}

type PayoutReader interface {
	Status(ctx context.Context, hostID uuid.UUID) (PayoutStatus, error)
}

type PayoutStarter interface {
	StartOnboarding(ctx context.Context, hostID uuid.UUID) (string, error)
}
