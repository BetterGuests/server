package main

import (
	"context"
	"fmt"
	"log/slog"
	"os"
	"strings"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/auth"
	"github.com/BetterGuests/BetterGuests-Server/internal/trust"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"
)

// GUEST_VERIFICATION chooses the booking rule:
//   - unset or "id_always": every guest needs a current ID check (the rule
//     before progressive verification);
//   - "progressive": every guest gives a verified phone and accepts the
//     guest agreement, and the ID check is needed only when a trigger fires
//     (docs/trust/PROGRESSIVE_VERIFICATION.md). Needs TRUST_HASH_KEY.
//
// Anything else stops the server, so a typo can't silently change the rule.
const (
	guestVerificationVariable = "GUEST_VERIFICATION"
	trustHashKeyVariable      = "TRUST_HASH_KEY"
)

func progressiveVerification(lookup func(string) string) (bool, error) {
	switch strings.ToLower(strings.TrimSpace(lookup(guestVerificationVariable))) {
	case "", "id_always":
		return false, nil
	case "progressive":
		return true, nil
	}
	return false, fmt.Errorf("%s must be \"id_always\" or \"progressive\"", guestVerificationVariable)
}

// clerkPhones reads an account's verified phone from Clerk.
type clerkPhones struct {
	accounts *accounts.PostgresAccountStore
	fetcher  *auth.ClerkNameFetcher
}

func (phones clerkPhones) VerifiedPhone(ctx context.Context, accountID uuid.UUID) (string, error) {
	clerkID, err := phones.accounts.ClerkUserID(ctx, accountID)
	if err != nil || clerkID == "" {
		return "", err
	}
	return phones.fetcher.VerifiedPhone(ctx, clerkID)
}

// buildTrust returns nil when GUEST_VERIFICATION isn't "progressive".
func buildTrust(pool *pgxpool.Pool, phones trust.PhoneSource, verified trust.VerificationChecker) (*trust.Service, error) {
	on, err := progressiveVerification(os.Getenv)
	if err != nil || !on {
		return nil, err
	}
	hasher, err := trust.NewHasher(os.Getenv(trustHashKeyVariable))
	if err != nil {
		return nil, fmt.Errorf("%s: %w", trustHashKeyVariable, err)
	}
	slog.Info("Progressive guest verification is on: ID checks only when a trigger fires")
	return trust.NewService(trust.NewPostgresStore(pool), phones, verified, hasher), nil
}
