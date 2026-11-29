package auth

import (
	"context"
	"errors"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

type liveToken struct{}

func (liveToken) VerifyIDToken(context.Context, string) (ClerkIdentity, error) {
	return ClerkIdentity{UserID: "user_gone"}, nil
}

type knownAccount struct{}

func (knownAccount) EnsureAccount(context.Context, accounts.Identity) (uuid.UUID, error) {
	return uuid.New(), nil
}

type everyoneDeleted struct{}

func (everyoneDeleted) IsDeleted(context.Context, uuid.UUID) (bool, error) { return true, nil }

func TestATokenThatOutlivesADeletedAccountIsRefused(t *testing.T) {
	service := NewAuthService(liveToken{}, knownAccount{}).WithDeletions(everyoneDeleted{})
	if _, err := service.Authenticate(context.Background(), "Bearer token"); !errors.Is(err, ErrUnauthenticated) {
		t.Fatalf("error = %v", err)
	}
}
