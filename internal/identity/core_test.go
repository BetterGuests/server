package identity

import (
	"bytes"
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/google/uuid"
)

func TestOnlyAnAdminApprovalReachesVerified(t *testing.T) {
	states := []State{StateNotStarted, StateAwaitingDocument, StateDocumentReceived, StateProcessing, StateManualReview, StateVerified, StateRejected, StateExpired, StateCancelled, StateRevoked}
	actions := []Action{ActionStart, ActionUpload, ActionSubmit, ActionProcessed, ActionProcessFail, ActionApprove, ActionReject, ActionRevoke, ActionRetry, ActionCancel, ActionExpire, ActionProcessError, ActionAutoApprove}
	for _, from := range states {
		for _, action := range actions {
			next, err := Transition(from, action)
			if err == nil && next == StateVerified && !(from == StateManualReview && (action == ActionApprove || action == ActionAutoApprove)) {
				t.Errorf("%s from %s reached verified", action, from)
			}
		}
	}
}

func TestProcessingFailureNeverApproves(t *testing.T) {
	if next, err := Transition(StateProcessing, ActionProcessError); err != nil || next != StateManualReview {
		t.Fatalf("process error -> %s, %v", next, err)
	}
}

func TestInvalidTransitionsAreRefused(t *testing.T) {
	for _, tc := range []struct {
		from   State
		action Action
	}{
		{StateNotStarted, ActionApprove},
		{StateAwaitingDocument, ActionSubmit},
		{StateProcessing, ActionCancel},
		{StateVerified, ActionUpload},
		{StateExpired, ActionStart},
		{StateRevoked, ActionApprove},
	} {
		if _, err := Transition(tc.from, tc.action); !errors.Is(err, ErrInvalidTransition) {
			t.Errorf("%s from %s: err = %v", tc.action, tc.from, err)
		}
	}
}

func TestHandoffTokenIsSingleUseExpiringAndAccountBound(t *testing.T) {
	token, hash, err := NewHandoffToken()
	if err != nil {
		t.Fatal(err)
	}
	if len(token) < 43 || bytes.Contains(hash, []byte(token)) {
		t.Fatalf("token %q too short or stored in clear", token)
	}
	owner, stranger := uuid.New(), uuid.New()
	now := time.Now()
	handoff := Handoff{SessionID: uuid.New(), AccountID: owner, Hash: hash, ExpiresAt: now.Add(HandoffLifetime)}

	if err := handoff.Redeemable(token, owner, now); err != nil {
		t.Errorf("owner, fresh: %v", err)
	}
	if err := handoff.Redeemable(token, stranger, now); !errors.Is(err, ErrHandoffAccount) {
		t.Errorf("another account: %v", err)
	}
	if err := handoff.Redeemable(token+"x", owner, now); !errors.Is(err, ErrHandoffInvalid) {
		t.Errorf("wrong token: %v", err)
	}
	if err := handoff.Redeemable(token, owner, now.Add(HandoffLifetime)); !errors.Is(err, ErrHandoffInvalid) {
		t.Errorf("expired: %v", err)
	}
	used := now
	handoff.UsedAt = &used
	if err := handoff.Redeemable(token, owner, now); !errors.Is(err, ErrHandoffInvalid) {
		t.Errorf("replayed: %v", err)
	}
}

func TestServiceSignatures(t *testing.T) {
	secret := []byte("0123456789abcdef0123456789abcdef")
	verifier, err := NewVerifier(secret)
	if err != nil {
		t.Fatal(err)
	}
	account := uuid.New()
	body := []byte(`{"document_type":"passport"}`)
	now := time.Now()
	signed := func() *httptestRequest {
		request := httptest.NewRequest("POST", "/internal/v1/sessions", bytes.NewReader(body))
		if err := Sign(request, secret, account, body, now); err != nil {
			t.Fatal(err)
		}
		return &httptestRequest{request}
	}

	good := signed()
	if got, err := verifier.Verify(good.Request, body); err != nil || got != account {
		t.Fatalf("valid request: %v %v", got, err)
	}
	if _, err := verifier.Verify(good.Request, body); !errors.Is(err, ErrBadSignature) {
		t.Error("a replayed request must be refused")
	}
	tampered := signed()
	if _, err := verifier.Verify(tampered.Request, []byte(`{"document_type":"license"}`)); !errors.Is(err, ErrBadSignature) {
		t.Error("a changed body must be refused")
	}
	swapped := signed()
	swapped.Request.Header.Set(HeaderAccount, uuid.NewString())
	if _, err := verifier.Verify(swapped.Request, body); !errors.Is(err, ErrBadSignature) {
		t.Error("a changed account must be refused")
	}
	// The query decides whether a barcode is read, so changing it breaks
	// the signature.
	upload := httptest.NewRequest("PUT", "/internal/v1/sessions/x/documents/back?document_type=drivers_license&issuing_region=TX", bytes.NewReader(nil))
	if err := Sign(upload, secret, account, nil, now); err != nil {
		t.Fatal(err)
	}
	upload.URL.RawQuery = "document_type=drivers_license&issuing_region=CA"
	if _, err := verifier.Verify(upload, nil); !errors.Is(err, ErrBadSignature) {
		t.Error("a changed query must be refused")
	}
	stale := signed()
	verifier.now = func() time.Time { return now.Add(3 * time.Minute) }
	if _, err := verifier.Verify(stale.Request, body); !errors.Is(err, ErrBadSignature) {
		t.Error("a stale request must be refused")
	}
	if _, err := NewVerifier([]byte("short")); !errors.Is(err, ErrWeakServiceSecret) {
		t.Error("a short secret must be refused")
	}
}

type httptestRequest struct{ Request *http.Request }
