package identity

import (
	"context"
	"errors"
	"time"

	"github.com/google/uuid"
)

const PolicyVersion = "native-id-2026-11-29"

const BiometricPolicyVersion = "native-id-face-2026-11-29"

const SuggestedFaceThreshold = 0.363

type FaceMatchStatus string

const (
	FaceCompared           FaceMatchStatus = "compared"
	FaceNotFoundOnDocument FaceMatchStatus = "no_face_on_document"
	FaceNotFoundInSelfie   FaceMatchStatus = "no_face_in_selfie"
	FaceMatchUnavailable   FaceMatchStatus = "unavailable"
)

type FaceComparison struct {
	Status               FaceMatchStatus
	Score                float64
	SeveralFacesInSelfie bool
}

type FaceComparer interface {
	Compare(ctx context.Context, documentPhoto, selfie []byte) (FaceComparison, error)
}

type FaceMatch struct {
	Status               FaceMatchStatus `json:"status"`
	Score                *float64        `json:"score,omitempty"`
	SuggestedThreshold   float64         `json:"suggested_threshold"`
	SeveralFacesInSelfie bool            `json:"several_faces_in_selfie"`
}

// Requirements tell the website what to show. The default check never
// needs a selfie. When the comparison is available, it's offered as an
// option under its own consent version, except in FaceExcludedRegions.
type Requirements struct {
	PolicyVersion       string   `json:"policy_version"`
	SelfieRequired      bool     `json:"selfie_required"`
	FaceAvailable       bool     `json:"face_available,omitempty"`
	FacePolicyVersion   string   `json:"face_policy_version,omitempty"`
	FaceExcludedRegions []string `json:"face_excluded_regions,omitempty"`
}

const (
	// SessionLifetime is how long an unsubmitted session stays open.
	SessionLifetime = 30 * time.Minute
	// DefaultReviewLimit is how long a submitted document may wait for a
	// reviewer before the session closes and its images are deleted.
	// Configurable (IDENTITY_REVIEW_LIMIT_DAYS), capped at 90 days by the
	// database function. Pending legal review: docs/identity/DATA_RETENTION.md.
	// 7 days by default: short on purpose (625 ILCS 5/6-117.1(a), "strictly
	// necessary"); a person whose check closes unreviewed can start again.
	DefaultReviewLimit = 7 * 24 * time.Hour
)

type DocumentType string

const (
	DriversLicense DocumentType = "drivers_license"
	StateID        DocumentType = "state_id"
	Passport       DocumentType = "passport"
)

func (kind DocumentType) Valid() bool {
	return kind == DriversLicense || kind == StateID || kind == Passport
}

// Sides lists the photos a document type needs before it can be submitted.
// Licenses and state IDs need the back for the PDF417 barcode.
func (kind DocumentType) Sides() []Side {
	if kind == Passport {
		return []Side{SidePassport}
	}
	return []Side{SideFront, SideBack}
}

type Side string

const (
	SideFront    Side = "front"
	SideBack     Side = "back"
	SidePassport Side = "passport"
	SideSelfie   Side = "selfie"
)

func (side Side) fits(kind DocumentType) bool {
	for _, allowed := range kind.Sides() {
		if side == allowed {
			return true
		}
	}
	return false
}

type Assurance string

const (
	AssuranceNone             Assurance = "none"
	AssuranceDocumentReceived Assurance = "document_received"
	AssuranceDocumentReadable Assurance = "document_readable"
	AssuranceFormatValidated  Assurance = "format_validated"
	AssuranceSelfieCompared   Assurance = "selfie_compared"
)

// ReviewReason values match the database CHECK on review_reasons.
type ReviewReason string

const (
	ReasonBarcodeUnreadable   ReviewReason = "barcode_unreadable"
	ReasonMRZUnreadable       ReviewReason = "mrz_unreadable"
	ReasonMRZCheckFailed      ReviewReason = "mrz_check_failed"
	ReasonDocumentExpired     ReviewReason = "document_expired"
	ReasonFieldsInconsistent  ReviewReason = "fields_inconsistent"
	ReasonQualityLow          ReviewReason = "quality_low"
	ReasonProcessingError     ReviewReason = "processing_error"
	ReasonUnsupportedDocument ReviewReason = "unsupported_document"
)

// DecisionReason values match the database CHECK on decision_reason.
type DecisionReason string

const (
	DecisionDocumentReviewed    DecisionReason = "document_reviewed"
	DecisionUnreadable          DecisionReason = "unreadable"
	DecisionExpired             DecisionReason = "expired"
	DecisionMismatch            DecisionReason = "mismatch"
	DecisionSuspectedTampering  DecisionReason = "suspected_tampering"
	DecisionUnsupportedDocument DecisionReason = "unsupported_document"
	DecisionRevokedByTeam       DecisionReason = "revoked_by_team"
	// Set by the worker only, when the account was deleted.
	DecisionAccountDeleted DecisionReason = "account_deleted"
)

func (reason DecisionReason) rejects() bool {
	switch reason {
	case DecisionUnreadable, DecisionExpired, DecisionMismatch, DecisionSuspectedTampering, DecisionUnsupportedDocument:
		return true
	}
	return false
}

type Session struct {
	ID              uuid.UUID      `json:"id"`
	AccountID       uuid.UUID      `json:"-"`
	State           State          `json:"state"`
	DocumentType    DocumentType   `json:"document_type,omitempty"`
	ExpiresAt       time.Time      `json:"expires_at"`
	SubmittedAt     *time.Time     `json:"submitted_at,omitempty"`
	Assurance       Assurance      `json:"assurance"`
	ReviewReasons   []ReviewReason `json:"review_reasons"`
	DecisionReason  DecisionReason `json:"decision_reason,omitempty"`
	DecidedAt       *time.Time     `json:"decided_at,omitempty"`
	SidesUploaded   []Side         `json:"sides_uploaded"`
	PhoneConnected  bool           `json:"phone_connected"`
	DocumentsGone   bool           `json:"documents_deleted"`
	CreatedAt       time.Time      `json:"created_at"`
	IssuingCountry  string         `json:"issuing_country,omitempty"`
	IssuingRegion   string         `json:"issuing_region,omitempty"`
	DocumentExpires *time.Time     `json:"document_expires_month,omitempty"`
	PolicyVersion   string         `json:"-"`
	SelfieRequired  bool           `json:"selfie_required,omitempty"`
}

// Started is returned once, when a session is created. HandoffToken goes in
// the QR code's URL fragment and is never stored in plain form.
type Started struct {
	Session      Session   `json:"session"`
	HandoffToken string    `json:"handoff_token"`
	HandoffUntil time.Time `json:"handoff_expires_at"`
}

// Document is a stored photo's metadata. The image itself is in the private
// bucket under ObjectKey.
type Document struct {
	ID        uuid.UUID `json:"id"`
	SessionID uuid.UUID `json:"-"`
	Side      Side      `json:"side"`
	ObjectKey string    `json:"-"`
	SizeBytes int       `json:"size_bytes"`
	Width     int       `json:"width"`
	Height    int       `json:"height"`
	Quality   Quality   `json:"quality"`
	CreatedAt time.Time `json:"created_at"`
	Deleted   bool      `json:"deleted"`
}

type ReviewItem struct {
	Session   Session    `json:"session"`
	Documents []Document `json:"documents"`
	FaceMatch *FaceMatch `json:"face_match,omitempty"`
}

var (
	ErrNotFound          = errors.New("no ID check found")
	ErrConsentRequired   = errors.New("agree to the ID check terms to continue")
	ErrPolicyOutdated    = errors.New("the ID check terms changed; review them again")
	ErrWrongSide         = errors.New("that photo isn't needed for this document")
	ErrUnknownDocument   = errors.New("choose a driver's license, state ID or passport")
	ErrDocumentChanged   = errors.New("this check is for a different document type; start over to switch")
	ErrSidesMissing      = errors.New("add every side of the document before sending")
	ErrNotReviewer       = errors.New("only the BetterGuest team can review ID checks")
	ErrOwnReview         = errors.New("you can't review your own ID check")
	ErrDecisionReason    = errors.New("choose a reason for this decision")
	ErrServiceDisabled   = errors.New("the ID check isn't available right now")
	ErrAlreadyVerified   = errors.New("your ID is already verified")
	ErrTooManyAttempts   = errors.New("too many tries; wait a few minutes and try again")
	ErrStorageNotSetUp   = errors.New("ID document storage is not set up")
	ErrDocumentsUnloaded = errors.New("the document photos are no longer stored")
	ErrSideNotOffered    = errors.New("choose a document type and side")
	ErrBiometricConsent  = errors.New("agree to the selfie comparison terms before adding a selfie")
	ErrSelfieMissing     = errors.New("add your selfie before sending")
)
