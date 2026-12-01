package accounts

import (
	"cmp"
	"context"
	"errors"
	"sync"

	"github.com/google/uuid"
)

var (
	ErrInvalidClerkUserID = errors.New("clerk user ID is required")
	ErrSignUpTaken        = errors.New("sign-up belongs to another account")
)

var clerkNamespace = uuid.MustParse("4bf672a5-58a7-4f37-8903-731e3d495c74")

type AccountService struct {
	store   AccountStore
	ensured sync.Map
}

func NewAccountService(store AccountStore) *AccountService {
	return &AccountService{store: store}
}

func (service *AccountService) EnsureAccount(ctx context.Context, identity Identity) (uuid.UUID, error) {
	if identity.ClerkUserID == "" {
		return uuid.Nil, ErrInvalidClerkUserID
	}
	account := Account{ID: DeterministicID(cmp.Or(identity.OriginalClerkUserID, identity.ClerkUserID)), ClerkUserID: identity.ClerkUserID}
	if _, known := service.ensured.Load(account.ID); known {
		return account.ID, nil
	}
	if err := service.store.Ensure(ctx, account); err != nil {
		return uuid.Nil, err
	}
	service.ensured.Store(account.ID, struct{}{})
	return account.ID, nil
}

func DeterministicID(clerkUserID string) uuid.UUID {
	if clerkUserID == "" {
		return uuid.Nil
	}
	return uuid.NewSHA1(clerkNamespace, []byte(clerkUserID))
}

type userIDKey struct{}

func WithUserID(ctx context.Context, userID uuid.UUID) context.Context {
	return context.WithValue(ctx, userIDKey{}, userID)
}

func UserID(ctx context.Context) (uuid.UUID, bool) {
	userID, ok := ctx.Value(userIDKey{}).(uuid.UUID)
	return userID, ok && userID != uuid.Nil
}
