package clerkrelink

import (
	"context"

	"github.com/google/uuid"
)

const clerkPageSize = 100

type Link struct {
	OriginalClerkUserID string
	ClerkUserID         string
}

type StoredAccount struct {
	ID          uuid.UUID
	ClerkUserID string
}

type Report struct {
	Ready     []Link
	Done      []Link
	NoAccount []Link
	Blocked   []Link
	Changed   int
}

type Directory interface {
	MovedUsers(ctx context.Context) ([]Link, error)
}

type Store interface {
	Accounts(ctx context.Context, links []Link) ([]StoredAccount, error)
	Relink(ctx context.Context, links []Link) (int, error)
}
