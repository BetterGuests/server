package verification

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"regexp"
	"time"

	"github.com/google/uuid"
	"github.com/stripe/stripe-go/v82"
	"github.com/stripe/stripe-go/v82/identity/verificationsession"
	"github.com/stripe/stripe-go/v82/webhook"
)

const (
	stripeReturnParam   = "/verify?returned=stripe"
	stripeHandoffReturn = "/verify?returned=phone"
	stripeAccountKey    = "account_id"
	redactedStatus      = "redacted"
	stripeEventPrefix   = "identity.verification_session."
)

var (
	ErrStripeIdentityRequest = errors.New("stripe identity request failed")
	stripeSessionIDPattern   = regexp.MustCompile(`^vs_[A-Za-z0-9_]+$`)
)

var stripeSettlingEvents = map[string]bool{
	stripeEventPrefix + "processing":     true,
	stripeEventPrefix + "verified":       true,
	stripeEventPrefix + "requires_input": true,
	stripeEventPrefix + "canceled":       true,
}

type StripeIdentityClient struct {
	sessions verificationsession.Client
	webURL   string
}

func NewStripeIdentityClient(config Config) *StripeIdentityClient {
	return newStripeIdentityClient(config.StripeKey, config.WebURL, stripe.APIURL)
}

func newStripeIdentityClient(key, webURL, apiURL string) *StripeIdentityClient {
	backend := stripe.GetBackendWithConfig(stripe.APIBackend, &stripe.BackendConfig{
		URL:        stripe.String(apiURL),
		HTTPClient: &http.Client{Timeout: personaRequestTimeout},
	})
	return &StripeIdentityClient{sessions: verificationsession.Client{B: backend, Key: key}, webURL: webURL}
}

func (client *StripeIdentityClient) CreateInquiry(ctx context.Context, _, referenceID string) (Inquiry, error) {
	session, err := client.create(ctx, referenceID, stripeReturnParam)
	if err != nil {
		return Inquiry{}, err
	}
	return Inquiry{ID: session.ID, HostedURL: session.URL}, nil
}

func (client *StripeIdentityClient) CreateHandoffInquiry(ctx context.Context, _, referenceID string) (Inquiry, error) {
	session, err := client.create(ctx, referenceID, stripeHandoffReturn)
	if err != nil {
		return Inquiry{}, err
	}
	return Inquiry{ID: session.ID, OneTimeLink: session.URL}, nil
}

func (client *StripeIdentityClient) create(ctx context.Context, referenceID, returnPath string) (*stripe.IdentityVerificationSession, error) {
	params := &stripe.IdentityVerificationSessionParams{
		Type:              stripe.String(string(stripe.IdentityVerificationSessionTypeDocument)),
		ClientReferenceID: stripe.String(referenceID),
		ReturnURL:         stripe.String(client.webURL + returnPath),
		Options: &stripe.IdentityVerificationSessionOptionsParams{
			Document: &stripe.IdentityVerificationSessionOptionsDocumentParams{
				RequireLiveCapture:    stripe.Bool(true),
				RequireMatchingSelfie: stripe.Bool(true),
			},
		},
	}
	params.Context = ctx
	params.AddMetadata(stripeAccountKey, referenceID)
	session, err := client.sessions.New(params)
	if err != nil {
		return nil, fmt.Errorf("%w: create session: %v", ErrStripeIdentityRequest, err)
	}
	if session.ID == "" || session.URL == "" {
		return nil, fmt.Errorf("%w: response missing session id or url", ErrStripeIdentityRequest)
	}
	return session, nil
}

func (client *StripeIdentityClient) retrieve(ctx context.Context, sessionID string, expand ...string) (*stripe.IdentityVerificationSession, error) {
	if !stripeSessionIDPattern.MatchString(sessionID) {
		return nil, fmt.Errorf("%w: malformed session id", ErrStripeIdentityRequest)
	}
	params := &stripe.IdentityVerificationSessionParams{}
	params.Context = ctx
	for _, field := range expand {
		params.AddExpand(field)
	}
	session, err := client.sessions.Get(sessionID, params)
	if err != nil {
		return nil, fmt.Errorf("%w: read session: %w", ErrStripeIdentityRequest, err)
	}
	if session.ID != sessionID || session.Status == "" {
		return nil, fmt.Errorf("%w: response is not session %s", ErrStripeIdentityRequest, sessionID)
	}
	return session, nil
}

func (client *StripeIdentityClient) GetInquiry(ctx context.Context, sessionID string) (InquirySnapshot, error) {
	session, err := client.retrieve(ctx, sessionID, "verified_outputs", "verified_outputs.dob", "last_verification_report")
	if err != nil {
		return InquirySnapshot{}, err
	}
	snapshot := InquirySnapshot{ID: session.ID, Status: stripeCheckStatus(session), ReferenceID: stripeAccount(session)}
	if report := session.LastVerificationReport; report != nil && report.Created > 0 {
		snapshot.ChangedAt = time.Unix(report.Created, 0).UTC()
	}
	if snapshot.Status == "completed" {
		governmentID, err := stripeGovernmentID(session)
		if err != nil {
			return InquirySnapshot{}, err
		}
		snapshot.Included = []includedObject{governmentID}
	}
	return snapshot, nil
}

func stripeAccount(session *stripe.IdentityVerificationSession) string {
	if session.ClientReferenceID != "" {
		return session.ClientReferenceID
	}
	return session.Metadata[stripeAccountKey]
}

func stripeCheckStatus(session *stripe.IdentityVerificationSession) string {
	if session.Redaction != nil {
		return redactedStatus
	}
	switch session.Status {
	case stripe.IdentityVerificationSessionStatusVerified:
		return "completed"
	case stripe.IdentityVerificationSessionStatusProcessing:
		return "pending"
	case stripe.IdentityVerificationSessionStatusCanceled:
		return "expired"
	}
	if session.LastError != nil {
		return "failed"
	}
	return "created"
}

func stripeGovernmentID(session *stripe.IdentityVerificationSession) (includedObject, error) {
	attributes := previewGovernmentID{Status: passedCheckStatus}
	if outputs := session.VerifiedOutputs; outputs != nil {
		attributes.First, attributes.Last = outputs.FirstName, outputs.LastName
		if born := outputs.DOB; born != nil {
			attributes.Born = fmt.Sprintf("%04d-%02d-%02d", born.Year, born.Month, born.Day)
		}
	}
	if report := session.LastVerificationReport; report != nil && report.Document != nil {
		attributes.IDClass = string(report.Document.Type)
		attributes.CountryCode = report.Document.IssuingCountry
	}
	encoded, err := json.Marshal(attributes)
	if err != nil {
		return includedObject{}, fmt.Errorf("encode verified ID: %w", err)
	}
	return includedObject{Type: governmentIDType, Attributes: encoded}, nil
}

func (client *StripeIdentityClient) ResumeInquiry(ctx context.Context, sessionID string) (Inquiry, error) {
	session, err := client.retrieve(ctx, sessionID)
	if err != nil {
		return Inquiry{}, err
	}
	if session.Status == stripe.IdentityVerificationSessionStatusProcessing {
		return Inquiry{ID: session.ID}, nil
	}
	if session.URL == "" {
		return Inquiry{}, fmt.Errorf("%w: session %s cannot be resumed", ErrStripeIdentityRequest, sessionID)
	}
	return Inquiry{ID: session.ID, HostedURL: session.URL}, nil
}

func (client *StripeIdentityClient) RedactInquiry(ctx context.Context, sessionID string) error {
	if !stripeSessionIDPattern.MatchString(sessionID) {
		return fmt.Errorf("%w: malformed session id", ErrStripeIdentityRequest)
	}
	params := &stripe.IdentityVerificationSessionRedactParams{}
	params.Context = ctx
	_, err := client.sessions.Redact(sessionID, params)
	if err == nil || missingStripeSession(err) {
		return nil
	}
	if session, readErr := client.retrieve(ctx, sessionID); readErr == nil && session.Redaction != nil {
		return nil
	}
	return fmt.Errorf("%w: redact session: %v", ErrStripeIdentityRequest, err)
}

func missingStripeSession(err error) bool {
	var failure *stripe.Error
	return errors.As(err, &failure) && failure.Code == stripe.ErrorCodeResourceMissing
}

type StripeIdentityWebhooks struct {
	secret       string
	sessions     InquiryReader
	verification *VerificationService
}

func NewStripeIdentityWebhooks(secret string, sessions InquiryReader, verification *VerificationService) *StripeIdentityWebhooks {
	return &StripeIdentityWebhooks{secret: secret, sessions: sessions, verification: verification}
}

func (webhooks *StripeIdentityWebhooks) HandleWebhook(ctx context.Context, signature string, body []byte) error {
	event, err := webhook.ConstructEventWithOptions(body, signature, webhooks.secret, webhook.ConstructEventOptions{
		IgnoreAPIVersionMismatch: true,
	})
	if err != nil {
		return fmt.Errorf("%w: %v", ErrInvalidSignature, err)
	}
	if !stripeSettlingEvents[string(event.Type)] {
		return nil
	}
	var session struct {
		ID string `json:"id"`
	}
	if event.Data == nil || json.Unmarshal(event.Data.Raw, &session) != nil || session.ID == "" {
		return fmt.Errorf("%w: missing verification session", ErrInvalidPayload)
	}
	snapshot, err := webhooks.sessions.GetInquiry(ctx, session.ID)
	if err != nil {
		return fmt.Errorf("read session for %s: %w", event.Type, err)
	}
	accountID, err := uuid.Parse(snapshot.ReferenceID)
	if err != nil || accountID == uuid.Nil {
		return nil
	}
	_, err = webhooks.verification.applySnapshot(ctx, accountID, snapshot)
	return err
}
