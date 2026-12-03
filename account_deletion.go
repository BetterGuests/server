package main

import (
	"context"

	"github.com/BetterGuests/BetterGuests-Server/internal/accountdeletion"
	"github.com/BetterGuests/BetterGuests-Server/internal/auth"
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

type idData struct{ service *verification.DeletionService }

func (data idData) DeleteIDData(ctx context.Context, accountID uuid.UUID) error {
	_, err := data.service.DeleteIDData(ctx, accountID)
	return err
}
