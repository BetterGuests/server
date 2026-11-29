package testskip

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/verification"
	"github.com/google/uuid"
)

type identityStub struct {
	created   []verification.Verification
	completed []verification.Completion
	reasons   []verification.ReviewReason
}

func (stub *identityStub) Create(_ context.Context, record verification.Verification) error {
	stub.created = append(stub.created, record)
	return nil
}

func (stub *identityStub) Complete(_ context.Context, completion verification.Completion, judge verification.Judge) ([]verification.ReviewReason, error) {
	stub.completed = append(stub.completed, completion)
	stub.reasons = judge(verification.History{HasDecline: true, DuplicateIdentity: true})
	return stub.reasons, nil
}

func TestATesterCanPassTheirOwnIDCheck(t *testing.T) {
	stub := &identityStub{}
	accountID := uuid.New()
	recorder := httptest.NewRecorder()
	NewIDSkipHTTPHandler(NewIDSkipService(stub)).Skip(recorder, signedIn(t, accountID))
	if recorder.Code != http.StatusNoContent || len(stub.created) != 1 || len(stub.completed) != 1 || len(stub.reasons) != 0 {
		t.Fatalf("code = %d created = %+v completed = %+v reasons = %v", recorder.Code, stub.created, stub.completed, stub.reasons)
	}
	record, completion := stub.created[0], stub.completed[0]
	if record.AccountID != accountID || completion.AccountID != accountID || completion.InquiryID != record.PersonaInquiryID {
		t.Fatalf("record = %+v completion = %+v", record, completion)
	}
	if !strings.HasPrefix(record.PersonaInquiryID, verification.TestInquiryPrefix) || record.Status != verification.StatusCreated {
		t.Fatalf("record = %+v", record)
	}
	if len(completion.Fingerprint) != 0 || completion.Name != (verification.IDName{}) || completion.OccurredAt.IsZero() {
		t.Fatalf("completion = %+v", completion)
	}
}

func TestSomeoneSignedOutCannotSkipTheIDCheck(t *testing.T) {
	stub := &identityStub{}
	recorder := httptest.NewRecorder()
	NewIDSkipHTTPHandler(NewIDSkipService(stub)).Skip(recorder, httptest.NewRequest(http.MethodPost, "/api/v1/test/verification/skip", nil))
	if recorder.Code != http.StatusUnauthorized || len(stub.created) != 0 {
		t.Fatalf("code = %d created = %+v", recorder.Code, stub.created)
	}
}

func signedIn(t *testing.T, accountID uuid.UUID) *http.Request {
	t.Helper()
	request := httptest.NewRequest(http.MethodPost, "/api/v1/test/verification/skip", nil)
	return request.WithContext(accounts.WithUserID(request.Context(), accountID))
}
