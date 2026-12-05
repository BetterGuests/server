package manualid

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
)

type fakeStore struct {
	requests map[uuid.UUID]string
	verified map[uuid.UUID]uuid.UUID
}

func newFakeStore() *fakeStore {
	return &fakeStore{requests: map[uuid.UUID]string{}, verified: map[uuid.UUID]uuid.UUID{}}
}

func (store *fakeStore) Request(_ context.Context, accountID uuid.UUID, issuer string, _ time.Time) error {
	if _, seen := store.requests[accountID]; !seen {
		store.requests[accountID] = issuer
	}
	return nil
}

func (store *fakeStore) Open(context.Context, uuid.UUID) ([]Request, error) {
	open := []Request{}
	for accountID, issuer := range store.requests {
		if _, done := store.verified[accountID]; !done {
			open = append(open, Request{AccountID: accountID, Issuer: issuer})
		}
	}
	return open, nil
}

func (store *fakeStore) MarkVerified(_ context.Context, adminID, accountID uuid.UUID, _ time.Time) error {
	store.verified[accountID] = adminID
	return nil
}

type fakePasses struct{ references map[uuid.UUID]string }

func (passes *fakePasses) RecordPass(_ context.Context, accountID uuid.UUID, reference string, _ time.Time) error {
	passes.references[accountID] = reference
	return nil
}

type fakeAdmins map[uuid.UUID]bool

func (admins fakeAdmins) IsAdmin(_ context.Context, accountID uuid.UUID) (bool, error) {
	return admins[accountID], nil
}

type fakeEmails struct{}

func (fakeEmails) VerifiedEmail(context.Context, uuid.UUID) (string, error) {
	return "guest@example.test", nil
}

func newTestService() (*Service, *fakeStore, *fakePasses, uuid.UUID) {
	admin := uuid.New()
	store, passes := newFakeStore(), &fakePasses{references: map[uuid.UUID]string{}}
	return NewService(store, passes, fakeAdmins{admin: true}, fakeEmails{}), store, passes, admin
}

func TestOnlyNewHampshireAndRhodeIslandCanAskForAManualCheck(t *testing.T) {
	service, store, _, _ := newTestService()
	for _, issuer := range []string{"NH", "ri", " NH "} {
		if err := service.Ask(context.Background(), uuid.New(), issuer); err != nil {
			t.Fatalf("%q: %v", issuer, err)
		}
	}
	for _, issuer := range []string{"TX", "CA", "", "NHX"} {
		if err := service.Ask(context.Background(), uuid.New(), issuer); !errors.Is(err, ErrNotPassportOnly) {
			t.Fatalf("%q: got %v", issuer, err)
		}
	}
	if len(store.requests) != 3 {
		t.Fatalf("stored %d requests", len(store.requests))
	}
}

func TestTheTeamVerifiesAnOpenRequestWithAMarkedPass(t *testing.T) {
	service, store, passes, admin := newTestService()
	guest := uuid.New()
	if err := service.Ask(context.Background(), guest, "RI"); err != nil {
		t.Fatal(err)
	}
	open, err := service.Open(context.Background(), admin)
	if err != nil || len(open) != 1 || open[0].Email != "guest@example.test" {
		t.Fatalf("open = %+v, %v", open, err)
	}
	if err := service.Verify(context.Background(), admin, guest); err != nil {
		t.Fatal(err)
	}
	if !strings.HasPrefix(passes.references[guest], PassPrefix) || store.verified[guest] != admin {
		t.Fatalf("pass %q, verified by %v", passes.references[guest], store.verified[guest])
	}
	if err := service.Verify(context.Background(), admin, guest); !errors.Is(err, ErrNotFound) {
		t.Fatalf("second verify: %v", err)
	}
}

func TestOnlyTheTeamCanSeeOrVerifyRequests(t *testing.T) {
	service, _, passes, _ := newTestService()
	guest := uuid.New()
	if err := service.Ask(context.Background(), guest, "NH"); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Open(context.Background(), guest); !errors.Is(err, ErrNotFound) {
		t.Fatalf("guest listed requests: %v", err)
	}
	if err := service.Verify(context.Background(), guest, guest); !errors.Is(err, ErrNotFound) {
		t.Fatalf("guest verified themselves: %v", err)
	}
	if len(passes.references) != 0 {
		t.Fatal("a pass was recorded without the team")
	}
}

func TestTheTeamCannotVerifySomeoneWhoNeverAsked(t *testing.T) {
	service, _, passes, admin := newTestService()
	if err := service.Verify(context.Background(), admin, uuid.New()); !errors.Is(err, ErrNotFound) {
		t.Fatalf("got %v", err)
	}
	if len(passes.references) != 0 {
		t.Fatal("a pass was recorded without a request")
	}
}
