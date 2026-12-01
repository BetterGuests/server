package main

import (
	"context"
	"errors"
	"log/slog"
	"sync"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/auth"
	"github.com/BetterGuests/BetterGuests-Server/internal/contactinfo"
	"github.com/google/uuid"
)

const (
	nameLookupTimeout   = 10 * time.Second
	nameMissingRetry    = time.Minute
	nameRefreshInterval = 10 * time.Minute
)

type nameFetcher interface {
	PublicProfile(ctx context.Context, clerkUserID string) (auth.PublicProfile, error)
}

type namingProvisioner struct {
	inner      auth.AccountProvisioner
	fetcher    nameFetcher
	names      accounts.NameStore
	now        func() time.Time
	nextLookup sync.Map
}

func newNamingProvisioner(inner auth.AccountProvisioner, fetcher nameFetcher, names accounts.NameStore) *namingProvisioner {
	return &namingProvisioner{inner: inner, fetcher: fetcher, names: names, now: time.Now}
}

func (provisioner *namingProvisioner) EnsureAccount(ctx context.Context, identity accounts.Identity) (uuid.UUID, error) {
	accountID, err := provisioner.inner.EnsureAccount(ctx, identity)
	if err != nil {
		return uuid.Nil, err
	}
	if provisioner.claimLookup(accountID) {
		go provisioner.remember(accountID, identity.ClerkUserID)
	}
	return accountID, nil
}

func (provisioner *namingProvisioner) claimLookup(accountID uuid.UUID) bool {
	now := provisioner.now()
	claimed := now.Add(nameRefreshInterval)
	due, seen := provisioner.nextLookup.LoadOrStore(accountID, claimed)
	if !seen {
		return true
	}
	if at, ok := due.(time.Time); ok && now.Before(at) {
		return false
	}
	return provisioner.nextLookup.CompareAndSwap(accountID, due, claimed)
}

func (provisioner *namingProvisioner) remember(accountID uuid.UUID, clerkUserID string) {
	ctx, cancel := context.WithTimeout(context.Background(), nameLookupTimeout)
	defer cancel()

	profile, err := provisioner.fetcher.PublicProfile(ctx, clerkUserID)
	if errors.Is(err, auth.ErrNoDisplayName) {
		provisioner.nextLookup.Store(accountID, provisioner.now().Add(nameMissingRetry))
		return
	}
	if err != nil {
		slog.Warn("Look up account name", "error", err)
		provisioner.nextLookup.Delete(accountID)
		return
	}
	if contactinfo.FoundInName(profile.DisplayName) {
		slog.Warn("Account name holds contact details", "account_id", accountID)
		return
	}
	if err := provisioner.names.Remember(ctx, accountID, profile.DisplayName, profile.AvatarURL); err != nil {
		slog.Warn("Store account name", "error", err)
		provisioner.nextLookup.Delete(accountID)
	}
}
