package main

import (
	"context"
	"fmt"

	"github.com/BetterGuests/BetterGuests-Server/internal/accountdeletion"
	"github.com/BetterGuests/BetterGuests-Server/internal/auth"
	"github.com/BetterGuests/BetterGuests-Server/internal/settlements"
	"github.com/BetterGuests/BetterGuests-Server/internal/verification"
	"github.com/google/uuid"
)

type clerkSignIns struct{ remover *auth.ClerkAccountRemover }

func (signIns clerkSignIns) SignIn(ctx context.Context, clerkUserID string) (accountdeletion.SignIn, error) {
	found, err := signIns.remover.SignIn(ctx, clerkUserID)
	if err != nil {
		return accountdeletion.SignIn{}, err
	}
	return accountdeletion.SignIn{CanDelete: found.CanDelete, Emails: found.Emails}, nil
}

func (signIns clerkSignIns) RemoveSignIn(ctx context.Context, clerkUserID string) error {
	return signIns.remover.Remove(ctx, clerkUserID)
}

type hostPayouts struct {
	accounts settlements.AccountStore
	gateway  settlements.Gateway
}

func (payouts hostPayouts) CanBePaid(ctx context.Context, hostID uuid.UUID) (bool, error) {
	accountID, found, err := payouts.accounts.HostAccount(ctx, hostID)
	if err != nil || !found {
		return false, err
	}
	active, err := payouts.gateway.TransfersActive(ctx, accountID)
	if err != nil {
		return false, fmt.Errorf("check host account: %w", err)
	}
	return active, nil
}

type idData struct{ service *verification.DeletionService }

func (data idData) DeleteIDData(ctx context.Context, accountID uuid.UUID) error {
	_, err := data.service.DeleteIDData(ctx, accountID)
	return err
}
