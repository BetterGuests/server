package verification

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

type stubStatus struct {
	status Status
	found  bool
	err    error
}

func (stub stubStatus) Attempts(context.Context, uuid.UUID) ([]Attempt, error) {
	if !stub.found {
		return nil, stub.err
	}
	return []Attempt{{Status: stub.status, CompletedAt: time.Now()}}, stub.err
}

func statusRequest(authenticated bool) *http.Request {
	request := httptest.NewRequest(http.MethodGet, "/api/v1/verification/status", nil)
	if authenticated {
		request = request.WithContext(accounts.WithUserID(request.Context(), uuid.New()))
	}
	return request
}

func TestStatusEndpointReportsEveryState(t *testing.T) {
	cases := []struct {
		name         string
		status       stubStatus
		wantStatus   string
		wantVerified bool
	}{
		{"never started", stubStatus{}, "none", false},
		{"in progress", stubStatus{status: StatusPending, found: true}, "pending", false},
		{"needs review", stubStatus{status: StatusNeedsReview, found: true}, "needs_review", false},
		{"declined", stubStatus{status: StatusDeclined, found: true}, "declined", false},
		{"failed", stubStatus{status: StatusFailed, found: true}, "failed", false},
		{"expired", stubStatus{status: StatusExpired, found: true}, "expired", false},
		{"completed", stubStatus{status: StatusCompleted, found: true}, "completed", true},
	}
	for _, test := range cases {
		t.Run(test.name, func(t *testing.T) {
			handler := NewHTTPHandler(test.status, nil)
			response := httptest.NewRecorder()
			handler.GetStatus(response, statusRequest(true))
			var decoded StatusResponse
			if err := json.Unmarshal(response.Body.Bytes(), &decoded); err != nil || response.Code != http.StatusOK {
				t.Fatalf("code = %d, err = %v", response.Code, err)
			}
			if decoded.Status != test.wantStatus || decoded.Verified != test.wantVerified {
				t.Fatalf("decoded = %+v", decoded)
			}
		})
	}
}

func TestStatusEndpointRequiresAuthenticationAndHidesErrors(t *testing.T) {
	handler := NewHTTPHandler(stubStatus{err: errors.New("pq: secret detail")}, nil)
	unauthenticated := httptest.NewRecorder()
	handler.GetStatus(unauthenticated, statusRequest(false))
	if unauthenticated.Code != http.StatusUnauthorized {
		t.Fatalf("code = %d", unauthenticated.Code)
	}
	failing := httptest.NewRecorder()
	handler.GetStatus(failing, statusRequest(true))
	if failing.Code != http.StatusInternalServerError || strings.Contains(failing.Body.String(), "secret detail") {
		t.Fatalf("code = %d body = %s", failing.Code, failing.Body)
	}
}
