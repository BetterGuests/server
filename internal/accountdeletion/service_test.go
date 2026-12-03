package accountdeletion

import (
	"context"
	"errors"
	"slices"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/cancellations"
	"github.com/google/uuid"
)

type stub struct {
	Store
	blockers    []Blocker
	hosted      []uuid.UUID
	signIn      SignIn
	cancellable bool
	idError     error
	removeError error
	steps       []string
}

func (s *stub) ClerkUserID(context.Context, uuid.UUID) (string, error) { return "user_1", nil }

func (s *stub) Blockers(context.Context, uuid.UUID) ([]Blocker, error) { return s.blockers, nil }

func (s *stub) HostedStaysAhead(context.Context, uuid.UUID) ([]uuid.UUID, error) {
	return s.hosted, nil
}

func (s *stub) TripsAhead(context.Context, uuid.UUID) (int, error) { return 0, nil }

func (s *stub) DeleteData(context.Context, uuid.UUID, []string) error {
	s.steps = append(s.steps, "data")
	return nil
}

func (s *stub) MarkSignInRemoved(context.Context, uuid.UUID) error {
	s.steps = append(s.steps, "marked")
	return nil
}

func (s *stub) SignIn(context.Context, string) (SignIn, error) { return s.signIn, nil }

func (s *stub) RemoveSignIn(context.Context, string) error {
	s.steps = append(s.steps, "sign-in")
	return s.removeError
}

func (s *stub) Options(context.Context, uuid.UUID, uuid.UUID) (cancellations.Options, error) {
	return cancellations.Options{CanCancel: s.cancellable}, nil
}

func (s *stub) Cancel(context.Context, uuid.UUID, uuid.UUID) (cancellations.Options, error) {
	s.steps = append(s.steps, "cancel")
	return cancellations.Options{}, nil
}

func (s *stub) DeleteIDData(context.Context, uuid.UUID) error {
	s.steps = append(s.steps, "id")
	return s.idError
}

func (s *stub) Disconnect(uuid.UUID) {}

func serviceOver(s *stub) *AccountDeletionService {
	return NewAccountDeletionService(Dependencies{Store: s, SignIns: s, Canceller: s, IDData: s, Disconnector: s})
}

func TestDelete(t *testing.T) {
	allowed := SignIn{CanDelete: true}
	failure := errors.New("provider down")
	cases := []struct {
		name  string
		stub  stub
		want  error
		steps []string
	}{
		{"nothing open", stub{signIn: allowed}, nil, []string{"id", "data", "sign-in", "marked"}},
		{"an open item blocks", stub{signIn: allowed, blockers: []Blocker{{Reason: Reason("open_item")}}}, ErrBlocked, nil},
		{"deleting turned off", stub{}, ErrTurnedOff, nil},
		{"data stays when ID deletion cannot be recorded", stub{signIn: allowed, idError: failure}, failure, []string{"id"}},
		{"a failed sign-in removal is left to retry", stub{signIn: allowed, removeError: failure}, nil, []string{"id", "data", "sign-in"}},
	}
	for _, test := range cases {
		t.Run(test.name, func(t *testing.T) {
			state := test.stub
			_, err := serviceOver(&state).Delete(context.Background(), uuid.New())
			if !errors.Is(err, test.want) {
				t.Fatalf("error = %v, want %v", err, test.want)
			}
			if !slices.Equal(state.steps, test.steps) {
				t.Fatalf("steps = %v, want %v", state.steps, test.steps)
			}
		})
	}
}
