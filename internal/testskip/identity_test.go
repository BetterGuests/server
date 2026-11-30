package testskip

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/verification"
	"github.com/google/uuid"
)

type recordedPass struct {
	accountID uuid.UUID
	reference string
	at        time.Time
}

type identityStub struct{ passes []recordedPass }

func (stub *identityStub) RecordPass(_ context.Context, accountID uuid.UUID, reference string, at time.Time) error {
	stub.passes = append(stub.passes, recordedPass{accountID: accountID, reference: reference, at: at})
	return nil
}

func TestATesterCanPassTheirOwnIDCheck(t *testing.T) {
	stub := &identityStub{}
	accountID := uuid.New()
	recorder := httptest.NewRecorder()
	NewIDSkipHTTPHandler(NewIDSkipService(stub)).Skip(recorder, signedIn(t, accountID))
	if recorder.Code != http.StatusNoContent || len(stub.passes) != 1 {
		t.Fatalf("code = %d passes = %+v", recorder.Code, stub.passes)
	}
	pass := stub.passes[0]
	if pass.accountID != accountID || !strings.HasPrefix(pass.reference, verification.TestPassPrefix) || pass.at.IsZero() {
		t.Fatalf("pass = %+v", pass)
	}
}

func TestSomeoneSignedOutCannotSkipTheIDCheck(t *testing.T) {
	stub := &identityStub{}
	recorder := httptest.NewRecorder()
	NewIDSkipHTTPHandler(NewIDSkipService(stub)).Skip(recorder, httptest.NewRequest(http.MethodPost, "/api/v1/test/verification/skip", nil))
	if recorder.Code != http.StatusUnauthorized || len(stub.passes) != 0 {
		t.Fatalf("code = %d passes = %+v", recorder.Code, stub.passes)
	}
}

func signedIn(t *testing.T, accountID uuid.UUID) *http.Request {
	t.Helper()
	request := httptest.NewRequest(http.MethodPost, "/api/v1/test/verification/skip", nil)
	return request.WithContext(accounts.WithUserID(request.Context(), accountID))
}
