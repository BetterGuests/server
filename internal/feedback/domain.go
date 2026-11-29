package feedback

import (
	"context"
	"time"

	"github.com/google/uuid"
)

type Kind string

const (
	KindBug  Kind = "bug"
	KindIdea Kind = "idea"
)

type Step string

const (
	StepGeneral      Step = "general"
	StepBooking      Step = "booking"
	StepHostApproval Step = "host_approval"
	StepArrival      Step = "arrival"
	StepCheckout     Step = "checkout"
	StepReviews      Step = "reviews"
	StepPayout       Step = "payout"
)

type Platform string

const (
	PlatformWeb Platform = "web"
	PlatformIOS Platform = "ios"
)

const (
	MaxMessageRunes     = 4000
	MaxPageRunes        = 300
	MaxScreenshotBytes  = 2 << 20
	listLimit           = 200
	maxRequestBodyBytes = 3 << 20
)

type Submission struct {
	Kind       Kind     `json:"kind"`
	Step       Step     `json:"step"`
	Message    string   `json:"message"`
	Platform   Platform `json:"platform"`
	Page       string   `json:"page"`
	Screenshot []byte   `json:"screenshot"`
}

type Entry struct {
	ID             uuid.UUID
	SenderID       uuid.UUID
	Submission     Submission
	ScreenshotType string
	CreatedAt      time.Time
}

type Receipt struct {
	ID        uuid.UUID `json:"id"`
	CreatedAt time.Time `json:"created_at"`
}

type Item struct {
	ID            uuid.UUID  `json:"id"`
	SenderName    string     `json:"sender_name"`
	Kind          Kind       `json:"kind"`
	Step          Step       `json:"step"`
	Message       string     `json:"message"`
	Platform      Platform   `json:"platform"`
	Page          string     `json:"page"`
	HasScreenshot bool       `json:"has_screenshot"`
	CreatedAt     time.Time  `json:"created_at"`
	ResolvedAt    *time.Time `json:"resolved_at,omitempty"`
}

type Screenshot struct {
	ContentType string
	Data        []byte
}

type Store interface {
	Create(ctx context.Context, entry Entry) error
	List(ctx context.Context, adminID uuid.UUID, open bool, limit int) ([]Item, error)
	Screenshot(ctx context.Context, adminID, feedbackID uuid.UUID) (Screenshot, error)
	Resolve(ctx context.Context, adminID, feedbackID uuid.UUID, at time.Time) error
}

type AdminChecker interface {
	IsAdmin(ctx context.Context, accountID uuid.UUID) (bool, error)
}

type Sender interface {
	Send(ctx context.Context, senderID uuid.UUID, submission Submission) (Receipt, error)
}

type Desk interface {
	List(ctx context.Context, adminID uuid.UUID, open bool) ([]Item, error)
	Screenshot(ctx context.Context, adminID, feedbackID uuid.UUID) (Screenshot, error)
	Resolve(ctx context.Context, adminID, feedbackID uuid.UUID) error
}
