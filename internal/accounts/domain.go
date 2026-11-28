package accounts

import (
	"context"

	"github.com/google/uuid"
)

type Identity struct {
	ClerkUserID         string
	OriginalClerkUserID string
}

type Account struct {
	ID          uuid.UUID
	ClerkUserID string
}

type AccountStore interface {
	Ensure(ctx context.Context, account Account) error
}

type NameStore interface {
	Remember(ctx context.Context, accountID uuid.UUID, displayName, avatarURL string) error
}
