package identity

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
)

var testSecret = []byte("0123456789abcdef0123456789abcdef-test-only")

func signedRequest(t *testing.T, secret []byte, method, path string, account uuid.UUID, body []byte) *http.Request {
	t.Helper()
	request := httptest.NewRequest(method, path, bytes.NewReader(body))
	if err := Sign(request, secret, account, body, time.Now()); err != nil {
		t.Fatal(err)
	}
	return request
}

func TestServiceRefusesUnsignedOrReplayedRequests(t *testing.T) {
	verifier, err := NewVerifier(testSecret)
	if err != nil {
		t.Fatal(err)
	}
	routes := NewHTTPHandler(NewService(nil, nil, nil), verifier, nil).Routes()
	account := uuid.New()

	unsigned := httptest.NewRecorder()
	routes.ServeHTTP(unsigned, httptest.NewRequest(http.MethodGet, "/internal/v1/status", nil))
	if unsigned.Code != http.StatusUnauthorized {
		t.Fatalf("unsigned: %d", unsigned.Code)
	}

	wrong := httptest.NewRecorder()
	routes.ServeHTTP(wrong, signedRequest(t, []byte("another-secret-that-is-32-bytes-long!!"), http.MethodGet, "/internal/v1/status", account, nil))
	if wrong.Code != http.StatusUnauthorized {
		t.Fatalf("wrong secret: %d", wrong.Code)
	}

	// A signed request for one path can't be replayed against another.
	request := signedRequest(t, testSecret, http.MethodPost, "/internal/v1/sessions/claim", account, []byte(`{"token":"x"}`))
	request.URL.Path = "/internal/v1/sessions"
	moved := httptest.NewRecorder()
	routes.ServeHTTP(moved, request)
	if moved.Code != http.StatusUnauthorized {
		t.Fatalf("path swap: %d", moved.Code)
	}

	health := httptest.NewRecorder()
	routes.ServeHTTP(health, httptest.NewRequest(http.MethodGet, "/health", nil))
	if health.Code != http.StatusOK || health.Body.Len() != 0 {
		t.Fatalf("health: %d %q", health.Code, health.Body.String())
	}
}

func TestServiceOverHTTPAgainstPostgres(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	verifier, err := NewVerifier(testSecret)
	if err != nil {
		t.Fatal(err)
	}
	service := NewService(f.store, f.objects, scriptedReader{passport: PassportFacts{Read: true, MRZ: MRZ{IssuingState: "CAN", ExpiresOn: time.Now().AddDate(4, 0, 0)}}})
	routes := NewHTTPHandler(service, verifier, nil).Routes()
	call := func(method, path string, body []byte) *httptest.ResponseRecorder {
		t.Helper()
		recorder := httptest.NewRecorder()
		routes.ServeHTTP(recorder, signedRequest(t, testSecret, method, path, guest, body))
		return recorder
	}

	if response := call(http.MethodPost, "/internal/v1/sessions", []byte(`{"consent":true,"policy_version":"`+PolicyVersion+`","account_id":"`+uuid.NewString()+`"}`)); response.Code != http.StatusBadRequest {
		t.Fatalf("a body naming an account must be refused: %d", response.Code)
	}
	response := call(http.MethodPost, "/internal/v1/sessions", []byte(`{"consent":true,"policy_version":"`+PolicyVersion+`"}`))
	if response.Code != http.StatusCreated {
		t.Fatalf("start: %d %s", response.Code, response.Body.String())
	}
	var started Started
	if err := json.Unmarshal(response.Body.Bytes(), &started); err != nil || started.HandoffToken == "" {
		t.Fatalf("start body: %s", response.Body.String())
	}
	if strings.Contains(response.Body.String(), guest.String()) {
		t.Fatal("the response includes the account id")
	}
	base := "/internal/v1/sessions/" + started.Session.ID.String()
	if response := call(http.MethodPut, base+"/documents/passport?document_type=passport", syntheticPhoto(t)); response.Code != http.StatusOK {
		t.Fatalf("upload: %d %s", response.Code, response.Body.String())
	}
	response = call(http.MethodPost, base+"/submit", nil)
	var submitted Session
	if err := json.Unmarshal(response.Body.Bytes(), &submitted); err != nil || submitted.State != StateManualReview || submitted.IssuingCountry != "CAN" {
		t.Fatalf("submit: %d %s", response.Code, response.Body.String())
	}
	if response := call(http.MethodGet, "/internal/v1/reviews", nil); response.Code != http.StatusForbidden {
		t.Fatalf("a guest opened the review queue: %d", response.Code)
	}
	if response := call(http.MethodGet, "/internal/v1/status", nil); response.Code != http.StatusOK || !strings.Contains(response.Body.String(), `"manual_review"`) {
		t.Fatalf("status: %d %s", response.Code, response.Body.String())
	}
}

type flakyObjects struct {
	*memoryObjects
	fail bool
}

func (objects *flakyObjects) Remove(ctx context.Context, key string) error {
	if objects.fail {
		return errors.New("bucket unavailable")
	}
	return objects.memoryObjects.Remove(ctx, key)
}

type workerStoreStub struct {
	candidates []DeletionCandidate
	marked     []uuid.UUID
}

func (stub *workerStoreStub) CloseStale(context.Context, time.Duration) (int, error) { return 0, nil }

func (stub *workerStoreStub) DocumentsToDelete(context.Context, int) ([]DeletionCandidate, error) {
	var left []DeletionCandidate
	for _, candidate := range stub.candidates {
		marked := false
		for _, id := range stub.marked {
			marked = marked || id == candidate.DocumentID
		}
		if !marked {
			left = append(left, candidate)
		}
	}
	return left, nil
}

func (stub *workerStoreStub) MarkDeleted(_ context.Context, id uuid.UUID) error {
	stub.marked = append(stub.marked, id)
	return nil
}

func TestWorkerMarksPhotosDeletedOnlyAfterTheBucketConfirms(t *testing.T) {
	objects := &flakyObjects{memoryObjects: newMemoryObjects(), fail: true}
	key := documentKey(uuid.New(), uuid.New())
	_ = objects.Write(context.Background(), key, "image/jpeg", []byte{1})
	store := &workerStoreStub{candidates: []DeletionCandidate{{DocumentID: uuid.New(), ObjectKey: key}}}
	worker := NewWorker(store, objects, 0)

	report, err := worker.RunOnce(context.Background())
	if err != nil || report.FailedDeletes != 1 || len(store.marked) != 0 {
		t.Fatalf("failing bucket: report %+v, marked %d, err %v", report, len(store.marked), err)
	}
	objects.fail = false
	report, err = worker.RunOnce(context.Background())
	if err != nil || report.Deleted != 1 || len(store.marked) != 1 || objects.count() != 0 {
		t.Fatalf("retry: report %+v, marked %d, objects %d, err %v", report, len(store.marked), objects.count(), err)
	}
}

func TestPassportReaderUsesOnlyTheMRZBand(t *testing.T) {
	// ICAO Doc 9303 Part 4 specimen (fictional "Utopia" passport).
	specimen := "P<UTOERIKSSON<<ANNA<MARIA<<<<<<<<<<<<<<<<<<<\nL898902C36UTO7408122F1204159ZE184226B<<<<<10\n"
	var gotArgs []string
	reader := &DocumentReader{
		run: func(_ context.Context, name string, arguments ...string) ([]byte, error) {
			gotArgs = append([]string{name}, arguments...)
			return []byte("noise line\n" + specimen), nil
		},
		now: func() time.Time { return time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC) },
	}
	facts, err := reader.ReadPassport(context.Background(), syntheticPhoto(t))
	if err != nil || !facts.Read || !facts.MRZ.ChecksPass() || facts.MRZ.IssuingState != "UTO" {
		t.Fatalf("facts = %+v, err = %v", facts, err)
	}
	if gotArgs[0] != mrzTool || !strings.Contains(strings.Join(gotArgs, " "), "tessedit_char_whitelist="+mrzAlphabet) {
		t.Fatalf("tesseract called with %v", gotArgs)
	}
	outcome := Assess(Passport, nil, LicenseFacts{}, facts, reader.now())
	if len(outcome.Reasons) != 1 || outcome.Reasons[0] != ReasonDocumentExpired {
		t.Fatalf("the specimen expired in 2012; reasons = %v", outcome.Reasons)
	}

	unreadable := &DocumentReader{run: func(context.Context, string, ...string) ([]byte, error) { return []byte("no zone here"), nil }, now: time.Now}
	if _, err := unreadable.ReadPassport(context.Background(), syntheticPhoto(t)); !errors.Is(err, ErrUnreadable) {
		t.Fatalf("unreadable err = %v", err)
	}
}

func TestReplayIsRefusedAcrossReplicas(t *testing.T) {
	f := newFixture(t)
	account := f.accounts(t, 1)[0]
	first, err := NewVerifier(testSecret)
	if err != nil {
		t.Fatal(err)
	}
	second, err := NewVerifier(testSecret)
	if err != nil {
		t.Fatal(err)
	}
	first.WithNonceStore(f.store)
	second.WithNonceStore(f.store)
	request := signedRequest(t, testSecret, http.MethodGet, "/internal/v1/status", account, nil)
	if _, err := first.Verify(request, nil); err != nil {
		t.Fatalf("first replica: %v", err)
	}
	// The same captured request sent to another replica, which has never
	// seen it in memory, must still be refused.
	if _, err := second.Verify(request, nil); !errors.Is(err, ErrBadSignature) {
		t.Fatalf("replay on a second replica: %v", err)
	}
	if _, err := f.store.ForgetOldNonces(f.ctx); err != nil {
		t.Fatal(err)
	}
}
