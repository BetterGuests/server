package verification

import (
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
)

type stripeCall struct {
	method string
	path   string
	form   url.Values
}

func fakeStripe(t *testing.T, respond func(stripeCall) (int, string)) (*StripeIdentityClient, *[]stripeCall) {
	t.Helper()
	calls := &[]stripeCall{}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		form, _ := url.ParseQuery(string(body))
		for key, values := range r.URL.Query() {
			form[key] = values
		}
		call := stripeCall{r.Method, r.URL.Path, form}
		*calls = append(*calls, call)
		status, response := respond(call)
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(status)
		_, _ = io.WriteString(w, response)
	}))
	t.Cleanup(server.Close)
	return newStripeIdentityClient("rk_test_x", "https://app.example.com", server.URL), calls
}

func answer(response string) func(stripeCall) (int, string) {
	return func(stripeCall) (int, string) { return http.StatusOK, response }
}

func verifiedSession(accountID uuid.UUID) string {
	return fmt.Sprintf(`{"id":"vs_1","object":"identity.verification_session","status":"verified","client_reference_id":%q,
		"verified_outputs":{"first_name":"Ada","last_name":"Lovelace","dob":{"year":1990,"month":12,"day":9}},
		"last_verification_report":{"id":"vr_1","object":"identity.verification_report","created":%d}}`, accountID, testNow.Add(-time.Minute).Unix())
}

func TestAStripeCheckAsksForADocumentAndAMatchingSelfie(t *testing.T) {
	client, calls := fakeStripe(t, answer(`{"id":"vs_1","status":"requires_input","url":"https://verify.stripe.com/start/x"}`))
	inquiry, err := client.CreateInquiry(context.Background(), "ignored", "account-1")
	if err != nil {
		t.Fatal(err)
	}
	if inquiry.ID != "vs_1" || inquiry.HostedURL != "https://verify.stripe.com/start/x" || inquiry.OneTimeLink != "" {
		t.Fatalf("inquiry = %+v", inquiry)
	}
	form := (*calls)[0].form
	for key, want := range map[string]string{
		"type": "document", "options[document][require_matching_selfie]": "true",
		"client_reference_id": "account-1", "metadata[account_id]": "account-1",
		"return_url": "https://app.example.com/verify?returned=stripe",
	} {
		if form.Get(key) != want {
			t.Fatalf("%s = %q, want %q", key, form.Get(key), want)
		}
	}
}

func TestAStripePhoneHandoffReturnsThePhoneToItsOwnPage(t *testing.T) {
	client, calls := fakeStripe(t, answer(`{"id":"vs_1","status":"requires_input","url":"https://verify.stripe.com/start/x"}`))
	inquiry, err := client.CreateHandoffInquiry(context.Background(), "", "account-1")
	if err != nil || inquiry.OneTimeLink != "https://verify.stripe.com/start/x" {
		t.Fatalf("inquiry = %+v err = %v", inquiry, err)
	}
	if got := (*calls)[0].form.Get("return_url"); got != "https://app.example.com/verify?returned=phone" {
		t.Fatalf("return_url = %q", got)
	}
}

func TestAVerifiedStripeSessionCompletesTheCheckWithTheIDName(t *testing.T) {
	_, store, accountID := seededService(t)
	store.rows["vs_1"] = &Verification{AccountID: accountID, PersonaInquiryID: "vs_1", Status: StatusCreated}
	client, calls := fakeStripe(t, answer(verifiedSession(accountID)))
	snapshot, err := client.GetInquiry(context.Background(), "vs_1")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := lookupService(store, &lookupInquiries{}).applySnapshot(context.Background(), accountID, snapshot); err != nil {
		t.Fatal(err)
	}
	if len(store.completions) != 1 {
		t.Fatalf("completions = %+v", store.completions)
	}
	completion := store.completions[0]
	if completion.Name.First != "Ada" || completion.Name.Last != "Lovelace" || completion.Unreadable || completion.UnderAge ||
		!completion.OccurredAt.Equal(testNow.Add(-time.Minute)) {
		t.Fatalf("completion = %+v", completion)
	}
	_, birthDate := passedGovernmentID(snapshot.Included)
	if birthDate != "1990-12-09" {
		t.Fatalf("birth date = %q", birthDate)
	}
	expanded := strings.Join(valuesWithPrefix((*calls)[0].form, "expand"), " ")
	for _, field := range []string{"verified_outputs", "verified_outputs.dob", "last_verification_report"} {
		if !strings.Contains(" "+expanded+" ", " "+field+" ") {
			t.Fatalf("expand = %q, missing %s", expanded, field)
		}
	}
}

func valuesWithPrefix(form url.Values, prefix string) []string {
	var found []string
	for key, values := range form {
		if strings.HasPrefix(key, prefix) {
			found = append(found, values...)
		}
	}
	return found
}

func TestStripeSessionStatesMapToCheckStates(t *testing.T) {
	for response, want := range map[string]string{
		`{"id":"vs_1","status":"requires_input"}`:                                                      "created",
		`{"id":"vs_1","status":"requires_input","last_error":{"code":"selfie_face_mismatch"}}`:         "failed",
		`{"id":"vs_1","status":"processing"}`:                                                          "pending",
		`{"id":"vs_1","status":"canceled"}`:                                                            "expired",
		`{"id":"vs_1","status":"verified","redaction":{"status":"processing"}}`:                        "redacted",
		`{"id":"vs_1","status":"canceled","redaction":{"status":"redacted"},"client_reference_id":""}`: "redacted",
	} {
		client, _ := fakeStripe(t, answer(response))
		snapshot, err := client.GetInquiry(context.Background(), "vs_1")
		if err != nil || snapshot.Status != want {
			t.Fatalf("%s: status = %q err = %v, want %q", response, snapshot.Status, err, want)
		}
	}
}

func TestResumingAnUnfinishedStripeCheckGivesAFreshLink(t *testing.T) {
	client, _ := fakeStripe(t, answer(`{"id":"vs_1","status":"requires_input","url":"https://verify.stripe.com/start/y"}`))
	inquiry, err := client.ResumeInquiry(context.Background(), "vs_1")
	if err != nil || inquiry.HostedURL != "https://verify.stripe.com/start/y" {
		t.Fatalf("inquiry = %+v err = %v", inquiry, err)
	}
}

func TestResumingASubmittedStripeCheckDoesNotStartAnother(t *testing.T) {
	client, _ := fakeStripe(t, answer(`{"id":"vs_1","status":"processing"}`))
	inquiry, err := client.ResumeInquiry(context.Background(), "vs_1")
	if err != nil || inquiry.ID != "vs_1" || inquiry.HostedURL != "" {
		t.Fatalf("inquiry = %+v err = %v", inquiry, err)
	}
}

func TestRedactingAnAlreadyRedactedStripeCheckSucceeds(t *testing.T) {
	client, _ := fakeStripe(t, func(call stripeCall) (int, string) {
		if call.method == http.MethodPost {
			return http.StatusBadRequest, `{"error":{"type":"invalid_request_error","message":"already redacted"}}`
		}
		return http.StatusOK, `{"id":"vs_1","status":"canceled","redaction":{"status":"redacted"}}`
	})
	if err := client.RedactInquiry(context.Background(), "vs_1"); err != nil {
		t.Fatal(err)
	}
}

func TestARefusedStripeRedactionIsReportedSoItRetries(t *testing.T) {
	client, calls := fakeStripe(t, func(call stripeCall) (int, string) {
		if call.method == http.MethodPost {
			return http.StatusBadRequest, `{"error":{"type":"invalid_request_error","message":"still processing"}}`
		}
		return http.StatusOK, `{"id":"vs_1","status":"processing"}`
	})
	if err := client.RedactInquiry(context.Background(), "vs_1"); err == nil {
		t.Fatal("expected an error")
	}
	if (*calls)[0].path != "/v1/identity/verification_sessions/vs_1/redact" {
		t.Fatalf("path = %q", (*calls)[0].path)
	}
}

func signedStripeEvent(eventType string, at time.Time) (string, []byte) {
	body := []byte(fmt.Sprintf(`{"id":"evt_1","object":"event","type":%q,"data":{"object":{"id":"vs_1","object":"identity.verification_session"}}}`, eventType))
	mac := hmac.New(sha256.New, []byte(testSecret))
	fmt.Fprintf(mac, "%d.", at.Unix())
	mac.Write(body)
	return fmt.Sprintf("t=%d,v1=%s", at.Unix(), hex.EncodeToString(mac.Sum(nil))), body
}

func TestAStripeWebhookReadsTheSessionAndAppliesIt(t *testing.T) {
	_, store, accountID := seededService(t)
	store.rows["vs_1"] = &Verification{AccountID: accountID, PersonaInquiryID: "vs_1", Status: StatusCreated}
	client, _ := fakeStripe(t, answer(verifiedSession(accountID)))
	webhooks := NewStripeIdentityWebhooks(testSecret, client, lookupService(store, &lookupInquiries{}))
	header, body := signedStripeEvent("identity.verification_session.verified", time.Now())
	if err := webhooks.HandleWebhook(context.Background(), header, body); err != nil {
		t.Fatal(err)
	}
	if store.rows["vs_1"].Status != StatusCompleted {
		t.Fatalf("row = %+v", store.rows["vs_1"])
	}
}

func TestAnUnsignedStripeWebhookChangesNothing(t *testing.T) {
	client, calls := fakeStripe(t, answer(`{}`))
	webhooks := NewStripeIdentityWebhooks(testSecret, client, lookupService(newFakeStore(), &lookupInquiries{}))
	_, body := signedStripeEvent("identity.verification_session.verified", time.Now())
	err := webhooks.HandleWebhook(context.Background(), "t=1,v1=00", body)
	if !errors.Is(err, ErrInvalidSignature) || len(*calls) != 0 {
		t.Fatalf("err = %v calls = %v", err, *calls)
	}
}

func TestOtherStripeEventsAndOtherSessionsAreIgnored(t *testing.T) {
	client, calls := fakeStripe(t, answer(`{"id":"vs_1","status":"verified"}`))
	webhooks := NewStripeIdentityWebhooks(testSecret, client, lookupService(newFakeStore(), &lookupInquiries{}))
	header, body := signedStripeEvent("identity.verification_session.redacted", time.Now())
	if err := webhooks.HandleWebhook(context.Background(), header, body); err != nil || len(*calls) != 0 {
		t.Fatalf("err = %v calls = %v", err, *calls)
	}
	header, body = signedStripeEvent("identity.verification_session.verified", time.Now())
	if err := webhooks.HandleWebhook(context.Background(), header, body); err != nil {
		t.Fatalf("a session with no account should be ignored, got %v", err)
	}
}
