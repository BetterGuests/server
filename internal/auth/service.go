package auth

import (
	"context"
	"errors"
	"fmt"
	"strings"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

var (
	ErrUnauthenticated = errors.New("authentication required")
	ErrBanned          = errors.New("your account is suspended")

	errAccountDeleted = fmt.Errorf("%w: the account was deleted", ErrUnauthenticated)

	errUnknownSigningKey = errors.New("unknown clerk signing key")
)

type AuthService struct {
	verifier    TokenVerifier
	provisioner AccountProvisioner
	bans        BanChecker
	deletions   DeletionChecker
}

func NewAuthService(verifier TokenVerifier, provisioner AccountProvisioner) *AuthService {
	return &AuthService{verifier: verifier, provisioner: provisioner}
}

func (service *AuthService) WithBans(bans BanChecker) *AuthService {
	service.bans = bans
	return service
}

func (service *AuthService) WithDeletions(deletions DeletionChecker) *AuthService {
	service.deletions = deletions
	return service
}

func (service *AuthService) Authenticate(ctx context.Context, authorization string) (uuid.UUID, error) {
	rawToken, err := bearerToken(authorization)
	if err != nil {
		return uuid.Nil, ErrUnauthenticated
	}

	identity, err := service.verifier.VerifyIDToken(ctx, rawToken)
	if err != nil {
		return uuid.Nil, fmt.Errorf("%w: %v", ErrUnauthenticated, err)
	}
	if identity.UserID == "" {
		return uuid.Nil, ErrUnauthenticated
	}

	accountID, err := service.provisioner.EnsureAccount(ctx, accounts.Identity{
		ClerkUserID:         identity.UserID,
		OriginalClerkUserID: identity.OriginalUserID,
	})
	if err != nil {
		return uuid.Nil, fmt.Errorf("provision account: %w", err)
	}
	if err := service.refuseDeleted(ctx, accountID); err != nil {
		return uuid.Nil, err
	}
	if err := service.refuseBanned(ctx, accountID); err != nil {
		return uuid.Nil, err
	}
	return accountID, nil
}

func (service *AuthService) refuseDeleted(ctx context.Context, accountID uuid.UUID) error {
	if service.deletions == nil {
		return nil
	}
	deleted, err := service.deletions.IsDeleted(ctx, accountID)
	if err != nil {
		return fmt.Errorf("check account deletion: %w", err)
	}
	if deleted {
		return errAccountDeleted
	}
	return nil
}

func (service *AuthService) refuseBanned(ctx context.Context, accountID uuid.UUID) error {
	if service.bans == nil {
		return nil
	}
	banned, err := service.bans.IsBanned(ctx, accountID)
	if err != nil {
		return fmt.Errorf("check ban: %w", err)
	}
	if banned {
		return ErrBanned
	}
	return nil
}

func bearerToken(authorization string) (string, error) {
	scheme, token, found := strings.Cut(authorization, " ")
	if !found || !strings.EqualFold(scheme, "Bearer") || token == "" {
		return "", ErrUnauthenticated
	}
	return token, nil
}
