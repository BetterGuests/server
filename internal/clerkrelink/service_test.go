package clerkrelink

import (
	"context"
	"errors"
	"reflect"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
)

type directoryStub struct {
	links []Link
	err   error
}

func (stub directoryStub) MovedUsers(context.Context) ([]Link, error) { return stub.links, stub.err }

type storeStub struct {
	stored   []StoredAccount
	relinked []Link
}

func (stub *storeStub) Accounts(context.Context, []Link) ([]StoredAccount, error) {
	return stub.stored, nil
}

func (stub *storeStub) Relink(_ context.Context, links []Link) (int, error) {
	stub.relinked = links
	return len(links), nil
}

func link(original, current string) Link {
	return Link{OriginalClerkUserID: original, ClerkUserID: current}
}

func storedFor(original, clerkUserID string) StoredAccount {
	return StoredAccount{ID: accounts.DeterministicID(original), ClerkUserID: clerkUserID}
}

func fixture() (directoryStub, *storeStub) {
	directory := directoryStub{links: []Link{
		link("user_old_ready", "user_new_ready"),
		link("user_old_done", "user_new_done"),
		link("user_old_never", "user_new_never"),
		link("user_old_taken", "user_new_taken"),
		link("user_old_other", "user_new_other"),
	}}
	store := &storeStub{stored: []StoredAccount{
		storedFor("user_old_ready", "user_old_ready"),
		storedFor("user_old_done", "user_new_done"),
		storedFor("user_old_taken", "user_old_taken"),
		storedFor("user_new_taken", "user_new_taken"),
		storedFor("user_old_other", "user_someone_else"),
	}}
	return directory, store
}

func TestAPreviewSortsEveryMovedUserAndChangesNothing(t *testing.T) {
	directory, store := fixture()

	report, err := NewRelinkService(directory, store).Preview(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	want := Report{
		Ready:     []Link{link("user_old_ready", "user_new_ready")},
		Done:      []Link{link("user_old_done", "user_new_done")},
		NoAccount: []Link{link("user_old_never", "user_new_never")},
		Blocked:   []Link{link("user_old_taken", "user_new_taken"), link("user_old_other", "user_new_other")},
	}
	if !reflect.DeepEqual(report, want) {
		t.Fatalf("report = %+v", report)
	}
	if store.relinked != nil {
		t.Fatalf("a preview changed accounts: %+v", store.relinked)
	}
}

func TestApplyRelinksOnlyReadyAccounts(t *testing.T) {
	directory, store := fixture()

	report, err := NewRelinkService(directory, store).Apply(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if report.Changed != 1 || !reflect.DeepEqual(store.relinked, []Link{link("user_old_ready", "user_new_ready")}) {
		t.Fatalf("changed=%d relinked=%+v", report.Changed, store.relinked)
	}
}

func TestAFailedDirectoryReadChangesNothing(t *testing.T) {
	failure := errors.New("clerk down")
	store := &storeStub{}

	_, err := NewRelinkService(directoryStub{err: failure}, store).Apply(context.Background())
	if !errors.Is(err, failure) || store.relinked != nil {
		t.Fatalf("err=%v relinked=%+v", err, store.relinked)
	}
}
