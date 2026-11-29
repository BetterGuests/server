package auth

import (
	"context"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	clerk "github.com/clerk/clerk-sdk-go/v2"
	"github.com/google/uuid"
)

const (
	keyFreshFor      = time.Hour
	keyStaleLimit    = 24 * time.Hour
	keyRetryInterval = 10 * time.Second
	keyFetchTimeout  = 5 * time.Second
	clockLeeway      = 5 * time.Second
)

type keyFetcher func(ctx context.Context) (*clerk.JSONWebKeySet, error)

type ClerkIdentity struct {
	UserID         string
	OriginalUserID string
}

type sessionTokenClaims struct {
	UserID string `json:"userId"`
}

type ClerkConfig struct {
	SecretKey string
}

type TokenVerifier interface {
	VerifyIDToken(ctx context.Context, rawIDToken string) (ClerkIdentity, error)
}

type AccountProvisioner interface {
	EnsureAccount(ctx context.Context, identity accounts.Identity) (uuid.UUID, error)
}

type DeletionChecker interface {
	IsDeleted(ctx context.Context, accountID uuid.UUID) (bool, error)
}

type BanChecker interface {
	IsBanned(ctx context.Context, accountID uuid.UUID) (bool, error)
}
