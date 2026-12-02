package main

import (
	"context"
	"fmt"

	"github.com/google/uuid"
)

type clerkIDReader interface {
	ClerkUserID(ctx context.Context, accountID uuid.UUID) (string, error)
}

type emailFetcher interface {
	VerifiedEmail(ctx context.Context, clerkUserID string) (string, error)
}

type legalNameFetcher interface {
	LegalName(ctx context.Context, clerkUserID string) (string, string, error)
}

type accountLegalNames struct {
	accounts clerkIDReader
	fetcher  legalNameFetcher
}

func (names accountLegalNames) LegalName(ctx context.Context, accountID uuid.UUID) (string, string, error) {
	clerkUserID, err := names.accounts.ClerkUserID(ctx, accountID)
	if err != nil {
		return "", "", fmt.Errorf("find sign in identity: %w", err)
	}
	return names.fetcher.LegalName(ctx, clerkUserID)
}

type accountEmails struct {
	accounts clerkIDReader
	fetcher  emailFetcher
}

func (emails accountEmails) VerifiedEmail(ctx context.Context, accountID uuid.UUID) (string, error) {
	clerkUserID, err := emails.accounts.ClerkUserID(ctx, accountID)
	if err != nil {
		return "", fmt.Errorf("find sign in identity: %w", err)
	}
	return emails.fetcher.VerifiedEmail(ctx, clerkUserID)
}
