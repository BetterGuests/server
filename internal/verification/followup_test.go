package verification

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"slices"
	"sync/atomic"
	"testing"
	"time"

	"github.com/google/uuid"
)

func TestMain(m *testing.M) {
	personaRateLimitDelay = time.Millisecond
	os.Exit(m.Run())
}

func completedWebhook(t *testing.T, service *VerificationService, accountID uuid.UUID) error {
	t.Helper()
	body := eventBody(EventCompleted, "inq_1", accountID.String(), testNow)
	return service.HandleWebhook(context.Background(), signedHeader(testSecret, testNow, body), body)
}

func TestCompletionWithoutAReadableIDIsHeld(t *testing.T) {
	service, store, accountID := seededService(t)
	if err := completedWebhook(t, service, accountID); err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(store.held, []ReviewReason{ReasonIDUnreadable}) {
		t.Fatalf("held = %v", store.held)
	}
}

func TestCompletionWithoutAnIDInThePayloadReadsItFromPersona(t *testing.T) {
	_, store, accountID := seededService(t)
	inquiries := &lookupInquiries{snapshot: InquirySnapshot{
		Status: "completed", ReferenceID: accountID.String(), Included: []includedObject{passedIDObject(t)},
	}}
	if err := completedWebhook(t, lookupService(store, inquiries), accountID); err != nil {
		t.Fatal(err)
	}
	if len(store.held) != 0 || store.completions[0].Name.Last != "Lovelace" {
		t.Fatalf("held = %v completion = %+v", store.held, store.completions[0])
	}
}

func TestCompletionIsRetriedWhenTheIDCannotBeReadFromPersona(t *testing.T) {
	_, store, accountID := seededService(t)
	inquiries := &lookupInquiries{lookupErr: ErrPersonaRequest}
	err := completedWebhook(t, lookupService(store, inquiries), accountID)
	if !errors.Is(err, ErrPersonaRequest) || len(store.completions) != 0 {
		t.Fatalf("err = %v completions = %+v", err, store.completions)
	}
}

func TestStartReturnsACheckThatAlreadyFinished(t *testing.T) {
	for personaStatus, want := range map[string]Status{"completed": StatusCompleted, "approved": StatusCompleted, "needs_review": StatusNeedsReview} {
		for _, handoff := range []bool{false, true} {
			store := &openStore{fakeStore: newFakeStore(), openID: "inq_open"}
			accountID := uuid.New()
			store.rows["inq_open"] = &Verification{AccountID: accountID, PersonaInquiryID: "inq_open", Status: StatusCreated}
			inquiries := &lookupInquiries{snapshot: InquirySnapshot{
				Status: personaStatus, ReferenceID: accountID.String(), Included: []includedObject{passedIDObject(t)},
			}}
			service := lookupService(store, inquiries)
			start := service.StartVerification
			if handoff {
				start = service.StartHandoff
			}
			result, err := start(context.Background(), accountID, true)
			if err != nil || result.InquiryID != "inq_open" || result.Status != want || result.SessionToken != "" || len(inquiries.calls) != 0 {
				t.Fatalf("%s handoff=%v: result = %+v err = %v creations = %v", personaStatus, handoff, result, err, inquiries.calls)
			}
		}
	}
}

func TestStartStopsAtTheDailyLimitOfNewChecks(t *testing.T) {
	store := newFakeStore()
	store.started = DailyStartLimit
	inquiries := &fakeInquiries{inquiry: Inquiry{ID: "inq_1", SessionToken: "tok"}}
	_, err := newTestService(store, inquiries).StartVerification(context.Background(), uuid.New(), false)
	if !errors.Is(err, ErrTooManyStarts) || len(inquiries.calls) != 0 {
		t.Fatalf("err = %v calls = %v", err, inquiries.calls)
	}
}

func TestResumingAnOpenCheckDoesNotCountAgainstTheDailyLimit(t *testing.T) {
	store := &openStore{fakeStore: newFakeStore(), openID: "inq_open"}
	store.started = DailyStartLimit
	accountID := uuid.New()
	inquiries := &lookupInquiries{
		snapshot: InquirySnapshot{Status: "pending", ReferenceID: accountID.String()},
		resumed:  Inquiry{ID: "inq_open", SessionToken: "sess"},
	}
	result, err := lookupService(store, inquiries).StartVerification(context.Background(), accountID, false)
	if err != nil || result.SessionToken != "sess" {
		t.Fatalf("result = %+v err = %v", result, err)
	}
}

func TestPersonaClientRepeatsACreateUnderOneIdempotencyKey(t *testing.T) {
	var keys []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		keys = append(keys, r.Header.Get("Idempotency-Key"))
		if len(keys) == 1 {
			w.WriteHeader(http.StatusServiceUnavailable)
			return
		}
		w.WriteHeader(http.StatusCreated)
		_, _ = w.Write([]byte(`{"data":{"id":"inq_1"},"meta":{"session-token":"sess"}}`))
	}))
	defer server.Close()
	client := NewPersonaClient(Config{APIKey: "k", BaseURL: server.URL}, nil)
	for range 2 {
		if _, err := client.CreateInquiry(context.Background(), "t", "r"); err != nil {
			t.Fatal(err)
		}
	}
	if len(keys) != 3 || keys[0] == "" || keys[0] != keys[1] || keys[1] == keys[2] {
		t.Fatalf("keys = %v", keys)
	}
}

func TestPersonaClientDoesNotRetryARateLimitThatOutlastsTheDeadline(t *testing.T) {
	var requests atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		requests.Add(1)
		w.Header().Set("RateLimit-Reset", "30")
		w.WriteHeader(http.StatusTooManyRequests)
	}))
	defer server.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	_, err := NewPersonaClient(Config{APIKey: "k", BaseURL: server.URL}, nil).CreateInquiry(ctx, "t", "r")
	if !errors.Is(err, ErrPersonaRequest) || requests.Load() != 1 {
		t.Fatalf("err = %v requests = %d", err, requests.Load())
	}
}

func TestRetryDelayHonorsTheRateLimitReset(t *testing.T) {
	limited := func(reset string) *http.Response {
		header := http.Header{}
		header.Set("RateLimit-Reset", reset)
		return &http.Response{StatusCode: http.StatusTooManyRequests, Header: header}
	}
	for reset, want := range map[string]time.Duration{"12": 12 * time.Second, "900": time.Minute, "": personaRateLimitDelay, "soon": personaRateLimitDelay} {
		if got := retryDelay(limited(reset), 0); got != want {
			t.Errorf("reset %q: delay = %s, want %s", reset, got, want)
		}
	}
}

type fakeRechecks struct {
	waiting []UnsettledInquiry
	marked  []string
}

func (fake *fakeRechecks) InquiriesToRecheck(context.Context, int) ([]UnsettledInquiry, error) {
	return fake.waiting, nil
}

func (fake *fakeRechecks) MarkRechecked(_ context.Context, inquiryID string) error {
	fake.marked = append(fake.marked, inquiryID)
	return nil
}

func TestRecheckAppliesADecisionTheWebhookNeverDelivered(t *testing.T) {
	cases := []struct {
		name    string
		local   Status
		persona string
		want    Status
		applied int
	}{
		{"lost approval after review", StatusNeedsReview, "approved", StatusCompleted, 1},
		{"lost decline after review", StatusNeedsReview, "declined", StatusDeclined, 1},
		{"lost expiry", StatusCreated, "expired", StatusExpired, 1},
		{"still in review", StatusNeedsReview, "needs_review", StatusNeedsReview, 0},
		{"still open", StatusCreated, "pending", StatusCreated, 0},
	}
	for _, testCase := range cases {
		t.Run(testCase.name, func(t *testing.T) {
			_, store, accountID := seededService(t)
			store.rows["inq_1"].Status = testCase.local
			inquiries := &lookupInquiries{snapshot: InquirySnapshot{
				Status: testCase.persona, ReferenceID: accountID.String(), Included: []includedObject{passedIDObject(t)},
			}}
			rechecks := &fakeRechecks{waiting: []UnsettledInquiry{{AccountID: accountID, InquiryID: "inq_1", Status: testCase.local}}}
			if err := NewRecheckService(rechecks, inquiries, lookupService(store, inquiries)).RunOnce(context.Background()); err != nil {
				t.Fatal(err)
			}
			if store.rows["inq_1"].Status != testCase.want || store.applied != testCase.applied || len(rechecks.marked) != 1 {
				t.Fatalf("status = %s applied = %d marked = %v", store.rows["inq_1"].Status, store.applied, rechecks.marked)
			}
		})
	}
}

func TestRecheckMarksAnInquiryPersonaCannotReturnSoOthersAreNotBlocked(t *testing.T) {
	_, store, accountID := seededService(t)
	inquiries := &lookupInquiries{lookupErr: ErrPersonaRequest}
	rechecks := &fakeRechecks{waiting: []UnsettledInquiry{
		{AccountID: accountID, InquiryID: "inq_1", Status: StatusCreated},
		{AccountID: accountID, InquiryID: "inq_2", Status: StatusCreated},
	}}
	if err := NewRecheckService(rechecks, inquiries, lookupService(store, inquiries)).RunOnce(context.Background()); err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(rechecks.marked, []string{"inq_1", "inq_2"}) {
		t.Fatalf("marked = %v", rechecks.marked)
	}
}
