package hostdiscounts

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

type managerStub struct {
	hostID  uuid.UUID
	changes []TierChange
	err     error
}

func (stub *managerStub) Tiers(_ context.Context, hostID uuid.UUID) (Settings, error) {
	stub.hostID = hostID
	return settingsFrom(withDefaults(nil)), stub.err
}

func (stub *managerStub) ListingPercents(context.Context, uuid.UUID) (map[uuid.UUID]int, error) {
	return nil, nil
}

func (stub *managerStub) SetTiers(_ context.Context, hostID uuid.UUID, changes []TierChange) (Settings, error) {
	stub.hostID, stub.changes = hostID, changes
	return settingsFrom(withDefaults(nil)), stub.err
}

func request(method, body string, hostID uuid.UUID) *http.Request {
	req := httptest.NewRequest(method, "/api/v1/hosting/discount-tiers", strings.NewReader(body))
	if hostID != uuid.Nil {
		req = req.WithContext(accounts.WithUserID(req.Context(), hostID))
	}
	return req
}

func TestGetReturnsTheOwnTiersInTheAgreedShape(t *testing.T) {
	host := uuid.New()
	stub := &managerStub{}
	recorder := httptest.NewRecorder()
	NewHTTPHandler(stub).Get(recorder, request(http.MethodGet, "", host))
	const want = `{"tiers":[{"tier":"new","label":"New guests","percent":0},{"tier":"good","label":"Good guests","percent":5},{"tier":"great","label":"Great guests","percent":10},{"tier":"top","label":"Top guests","percent":15}],"max_percent":20}`
	if recorder.Code != http.StatusOK || strings.TrimSpace(recorder.Body.String()) != want || stub.hostID != host {
		t.Fatalf("status %d body %s host %s", recorder.Code, recorder.Body, stub.hostID)
	}
}

func TestWithoutSigningInNothingIsServed(t *testing.T) {
	for _, handler := range []http.HandlerFunc{NewHTTPHandler(&managerStub{}).Get, NewHTTPHandler(&managerStub{}).Put} {
		recorder := httptest.NewRecorder()
		handler(recorder, request(http.MethodGet, "{}", uuid.Nil))
		if recorder.Code != http.StatusUnauthorized {
			t.Fatalf("status %d", recorder.Code)
		}
	}
}

func TestPutPassesTheSignedInHostAndTheTiers(t *testing.T) {
	host := uuid.New()
	stub := &managerStub{}
	recorder := httptest.NewRecorder()
	body := `{"tiers":[{"tier":"new","percent":0},{"tier":"good","percent":7},{"tier":"great","percent":10},{"tier":"top","percent":15}]}`
	NewHTTPHandler(stub).Put(recorder, request(http.MethodPut, body, host))
	if recorder.Code != http.StatusOK || stub.hostID != host || len(stub.changes) != 4 || stub.changes[1].Percent != 7 {
		t.Fatalf("status %d host %s changes %+v", recorder.Code, stub.hostID, stub.changes)
	}
	var decoded Settings
	if err := json.Unmarshal(recorder.Body.Bytes(), &decoded); err != nil || len(decoded.Tiers) != 4 {
		t.Fatalf("body %s", recorder.Body)
	}
}

func TestPutRejectsBadRequests(t *testing.T) {
	cases := []struct {
		name string
		body string
		err  error
		want int
	}{
		{"not JSON", `nope`, nil, http.StatusBadRequest},
		{"unknown field", `{"tiers":[],"host_id":"x"}`, nil, http.StatusBadRequest},
		{"two values", `{"tiers":[]}{"tiers":[]}`, nil, http.StatusBadRequest},
		{"invalid percent", `{"tiers":[]}`, ErrInvalidPercent, http.StatusBadRequest},
		{"invalid tiers", `{"tiers":[]}`, ErrInvalidTiers, http.StatusBadRequest},
		{"storage failure", `{"tiers":[]}`, errors.New("database detail"), http.StatusInternalServerError},
	}
	for _, testCase := range cases {
		recorder := httptest.NewRecorder()
		NewHTTPHandler(&managerStub{err: testCase.err}).Put(recorder, request(http.MethodPut, testCase.body, uuid.New()))
		if recorder.Code != testCase.want {
			t.Errorf("%s: status %d", testCase.name, recorder.Code)
		}
		if strings.Contains(recorder.Body.String(), "database detail") {
			t.Errorf("%s: leaked internal detail", testCase.name)
		}
	}
}
