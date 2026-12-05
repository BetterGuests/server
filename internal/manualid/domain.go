// Package manualid lets a guest whose state's license can't be used by the ID
// check (New Hampshire, Rhode Island) and who has no passport ask for a
// manual check: a short live video call in which a team member looks at the
// license and records nothing about it. Only the request and who verified it
// are stored; the pass itself is an ordinary completed verification.
package manualid

import (
	"context"
	"errors"
	"time"

	"github.com/google/uuid"
)

// PassPrefix marks verifications passed on a live call, so they can be told
// apart from document checks.
const PassPrefix = "manual_call_"

var (
	ErrNotPassportOnly = errors.New("a manual check is only for New Hampshire and Rhode Island residents")
	ErrNotFound        = errors.New("not found")
)

type Request struct {
	AccountID   uuid.UUID `json:"account_id"`
	Name        string    `json:"name"`
	Email       string    `json:"email"`
	Issuer      string    `json:"issuer"`
	RequestedAt time.Time `json:"requested_at"`
}

type Store interface {
	Request(ctx context.Context, accountID uuid.UUID, issuer string, at time.Time) error
	Open(ctx context.Context, adminID uuid.UUID) ([]Request, error)
	MarkVerified(ctx context.Context, adminID, accountID uuid.UUID, at time.Time) error
}

type PassRecorder interface {
	RecordPass(ctx context.Context, accountID uuid.UUID, reference string, at time.Time) error
}

type AdminChecker interface {
	IsAdmin(ctx context.Context, accountID uuid.UUID) (bool, error)
}

type EmailLookup interface {
	VerifiedEmail(ctx context.Context, accountID uuid.UUID) (string, error)
}
