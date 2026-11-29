package accountdeletion

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"time"

	"github.com/google/uuid"
)

var (
	ErrBlocked     = errors.New("finish your open payments before deleting your account")
	ErrTurnedOff   = errors.New("deleting is turned off for your account, contact support")
	ErrNoSuchLogin = errors.New("sign-in not found")
)

type AccountDeletionService struct {
	deps Dependencies
}

func NewAccountDeletionService(deps Dependencies) *AccountDeletionService {
	return &AccountDeletionService{deps: deps}
}

func (service *AccountDeletionService) Preview(ctx context.Context, accountID uuid.UUID) (Preview, error) {
	planned, err := service.plan(ctx, accountID)
	if err != nil {
		return Preview{}, err
	}
	return planned.preview, nil
}

func (service *AccountDeletionService) Delete(ctx context.Context, accountID uuid.UUID) (Preview, error) {
	signIn, clerkUserID, err := service.signIn(ctx, accountID)
	if err != nil {
		return Preview{}, err
	}
	if !signIn.CanDelete {
		return Preview{}, ErrTurnedOff
	}
	planned, err := service.plan(ctx, accountID)
	if err != nil {
		return Preview{}, err
	}
	if !planned.preview.Allowed {
		return planned.preview, ErrBlocked
	}
	for _, stay := range planned.cancel {
		if _, err := service.deps.Canceller.Cancel(ctx, accountID, stay.bookingID, stay.refundCents); err != nil {
			return Preview{}, fmt.Errorf("cancel hosted stay %s: %w", stay.bookingID, err)
		}
	}
	if err := service.deps.IDData.DeleteIDData(ctx, accountID); err != nil {
		return Preview{}, fmt.Errorf("delete ID data: %w", err)
	}
	if err := service.deps.Store.DeleteData(ctx, accountID, signIn.Emails); err != nil {
		return Preview{}, err
	}
	service.deps.Disconnector.Disconnect(accountID)
	service.removeSignIn(context.WithoutCancel(ctx), Closure{AccountID: accountID, ClerkUserID: clerkUserID})
	return planned.preview, nil
}

func (service *AccountDeletionService) signIn(ctx context.Context, accountID uuid.UUID) (SignIn, string, error) {
	clerkUserID, err := service.deps.Store.ClerkUserID(ctx, accountID)
	if err != nil {
		return SignIn{}, "", err
	}
	if clerkUserID == "" {
		return SignIn{}, "", ErrNoSuchLogin
	}
	signIn, err := service.deps.SignIns.SignIn(ctx, clerkUserID)
	if err != nil {
		return SignIn{}, "", fmt.Errorf("read sign-in: %w", err)
	}
	return signIn, clerkUserID, nil
}

func (service *AccountDeletionService) plan(ctx context.Context, accountID uuid.UUID) (plan, error) {
	ahead, err := service.deps.Store.HostedStaysAhead(ctx, accountID)
	if err != nil {
		return plan{}, err
	}
	var planned plan
	cancelled := make(map[uuid.UUID]bool, len(ahead))
	for _, bookingID := range ahead {
		options, err := service.deps.Canceller.Options(ctx, accountID, bookingID)
		if err != nil {
			return plan{}, fmt.Errorf("read hosted stay %s: %w", bookingID, err)
		}
		if options.CanCancel {
			planned.cancel = append(planned.cancel, hostedStay{bookingID: bookingID, refundCents: options.RefundCents})
			cancelled[bookingID] = true
		}
	}
	blockers, err := service.blockers(ctx, accountID, cancelled)
	if err != nil {
		return plan{}, err
	}
	trips, err := service.deps.Store.TripsAhead(ctx, accountID)
	if err != nil {
		return plan{}, err
	}
	planned.preview = Preview{
		Allowed:           len(blockers) == 0,
		Blockers:          blockers,
		HostedStaysToVoid: len(planned.cancel),
		TripsAhead:        trips,
	}
	return planned, nil
}

func (service *AccountDeletionService) blockers(ctx context.Context, accountID uuid.UUID, cancelled map[uuid.UUID]bool) ([]Blocker, error) {
	found, err := service.deps.Store.Blockers(ctx, accountID)
	if err != nil {
		return nil, err
	}
	blocking := []Blocker{}
	var owed []Blocker
	for _, blocker := range found {
		switch {
		case blocker.Reason != ReasonPayoutOwed:
			blocking = append(blocking, blocker)
		case !cancelled[blocker.BookingID]:
			owed = append(owed, blocker)
		}
	}
	if len(owed) == 0 {
		return blocking, nil
	}
	payable, err := service.deps.Payouts.CanBePaid(ctx, accountID)
	if err != nil {
		return nil, fmt.Errorf("check payout setup: %w", err)
	}
	if !payable {
		blocking = append(blocking, owed...)
	}
	return blocking, nil
}

func (service *AccountDeletionService) removeSignIn(ctx context.Context, closure Closure) {
	if err := service.deps.SignIns.RemoveSignIn(ctx, closure.ClerkUserID); err != nil {
		slog.Error("Sign-in removal failed and will retry", "account_id", closure.AccountID, "error", err)
		return
	}
	if err := service.deps.Store.MarkSignInRemoved(ctx, closure.AccountID); err != nil {
		slog.Error("Sign-in removal not recorded and will retry", "account_id", closure.AccountID, "error", err)
	}
}

func (service *AccountDeletionService) FinishPending(ctx context.Context) error {
	if err := service.deps.Store.RemoveFinishedStayData(ctx); err != nil {
		return err
	}
	closures, err := service.deps.Store.Closures(ctx, closureBatch)
	if err != nil {
		return err
	}
	for _, closure := range closures {
		if ctx.Err() != nil {
			return ctx.Err()
		}
		service.removeSignIn(ctx, closure)
	}
	return nil
}

func (service *AccountDeletionService) Run(ctx context.Context) {
	ticker := time.NewTicker(closureInterval)
	defer ticker.Stop()
	for {
		if err := service.FinishPending(ctx); err != nil && ctx.Err() == nil {
			slog.Error("Account deletion follow-up failed", "error", err)
		}
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
	}
}
