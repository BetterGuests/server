package testskip

import (
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

func lookupOf(value string) func(string) string {
	return func(name string) string {
		if name == TestersVariable {
			return value
		}
		return ""
	}
}

func TestUnsetTestersAllowNobody(t *testing.T) {
	testers, err := TestersFromLookup(lookupOf(""))
	if err != nil {
		t.Fatal(err)
	}
	if testers.Allows(uuid.New()) {
		t.Error("an empty list must not allow anyone")
	}
}

func TestAllAllowsEveryone(t *testing.T) {
	testers, err := TestersFromLookup(lookupOf("ALL"))
	if err != nil {
		t.Fatal(err)
	}
	if !testers.Allows(uuid.New()) {
		t.Error("\"all\" must allow every account")
	}
}

func TestListedAccountsOnly(t *testing.T) {
	listed := uuid.New()
	testers, err := TestersFromLookup(lookupOf("user_2abc, " + listed.String()))
	if err != nil {
		t.Fatal(err)
	}
	if !testers.Allows(accounts.DeterministicID("user_2abc")) {
		t.Error("a listed Clerk user must be allowed")
	}
	if !testers.Allows(listed) {
		t.Error("a listed account ID must be allowed")
	}
	if testers.Allows(uuid.New()) {
		t.Error("an unlisted account must not be allowed")
	}
}

func TestUnreadableTestersAreRefused(t *testing.T) {
	for _, value := range []string{"alice@example.com", "all, user_2abc", "00000000-0000-0000-0000-000000000000", "not-a-uuid"} {
		if _, err := TestersFromLookup(lookupOf(value)); !errors.Is(err, ErrInvalidTesters) {
			t.Errorf("%q: err = %v, want ErrInvalidTesters", value, err)
		}
	}
}

func TestOnlyTestersHidesTheShortcut(t *testing.T) {
	tester := uuid.New()
	testers, _ := TestersFromLookup(lookupOf(tester.String()))
	reached := false
	handler := OnlyTesters(testers, func(w http.ResponseWriter, _ *http.Request) {
		reached = true
		w.WriteHeader(http.StatusNoContent)
	})

	cases := []struct {
		name      string
		account   *uuid.UUID
		status    int
		reachesIt bool
	}{
		{"listed tester", &tester, http.StatusNoContent, true},
		{"anyone else", ptr(uuid.New()), http.StatusNotFound, false},
		{"signed out", nil, http.StatusUnauthorized, false},
	}
	for _, tc := range cases {
		reached = false
		request := httptest.NewRequest(http.MethodPost, "/api/v1/test/verification/skip", nil)
		if tc.account != nil {
			request = request.WithContext(accounts.WithUserID(request.Context(), *tc.account))
		}
		recorder := httptest.NewRecorder()
		handler.ServeHTTP(recorder, request)
		if recorder.Code != tc.status || reached != tc.reachesIt {
			t.Errorf("%s: status %d reached %v, want %d %v", tc.name, recorder.Code, reached, tc.status, tc.reachesIt)
		}
	}
}

func ptr(id uuid.UUID) *uuid.UUID { return &id }
