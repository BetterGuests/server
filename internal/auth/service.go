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

// AgentTokens resolves limited tokens issued to AI agents (see agentoauth).
type AgentTokens interface {
	AccountForToken(ctx context.Context, token string) (uuid.UUID, error)
}

const agentTokenPrefix = "bgat_"

type AuthService struct {
	agents      AgentTokens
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

func (service *AuthService) WithAgentTokens(agents AgentTokens) *AuthService {
	service.agents = agents
	return service
}

// IsAgentToken reports whether the header carries an agent token, which may only
// reach the endpoints the authenticator's allowlist names.
func IsAgentToken(authorization string) bool {
	token, err := bearerToken(authorization)
	return err == nil && strings.HasPrefix(token, agentTokenPrefix)
}

func (service *AuthService) Authenticate(ctx context.Context, authorization string) (uuid.UUID, error) {
	rawToken, err := bearerToken(authorization)
	if err != nil {
		return uuid.Nil, ErrUnauthenticated
	}
	if strings.HasPrefix(rawToken, agentTokenPrefix) {
		return service.authenticateAgent(ctx, rawToken)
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

func (service *AuthService) authenticateAgent(ctx context.Context, token string) (uuid.UUID, error) {
	if service.agents == nil {
		return uuid.Nil, ErrUnauthenticated
	}
	accountID, err := service.agents.AccountForToken(ctx, token)
	if err != nil {
		return uuid.Nil, ErrUnauthenticated
	}
	if err := service.refuseDeleted(ctx, accountID); err != nil {
		return uuid.Nil, err
	}
	if err := service.refuseBanned(ctx, accountID); err != nil {
		return uuid.Nil, err
	}
	return accountID, nil
}
