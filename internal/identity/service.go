package identity

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"slices"
	"time"

	"github.com/google/uuid"
)

// Objects is the private document bucket. Keys never contain personal data.
type Objects interface {
	Write(ctx context.Context, key, contentType string, data []byte) error
	Read(ctx context.Context, key string, maxBytes int64) ([]byte, error)
	Remove(ctx context.Context, key string) error
}

// Reader extracts machine-readable data from document photos, in memory.
// Implementations must not send images anywhere.
type Reader interface {
	ReadLicense(ctx context.Context, back []byte) (LicenseFacts, error)
	ReadPassport(ctx context.Context, page []byte) (PassportFacts, error)
}

// Store is the persistence the service needs (PostgresStore in production).
type Store interface {
	Start(ctx context.Context, accountID uuid.UUID, policyVersion string) (Started, error)
	Claim(ctx context.Context, accountID uuid.UUID, token string) (Session, error)
	Session(ctx context.Context, accountID, sessionID uuid.UUID) (Session, error)
	Latest(ctx context.Context, accountID uuid.UUID) (Session, error)
	SaveDocument(ctx context.Context, accountID, sessionID uuid.UUID, kind DocumentType, document Document) (string, error)
	Submit(ctx context.Context, accountID, sessionID uuid.UUID) (Session, []Document, bool, error)
	RecordOutcome(ctx context.Context, accountID, sessionID uuid.UUID, action Action, outcome Outcome) (Session, error)
	Cancel(ctx context.Context, accountID, sessionID uuid.UUID) (Session, error)
	ReviewQueue(ctx context.Context, reviewerID uuid.UUID, limit int) ([]Session, error)
	ReviewItem(ctx context.Context, reviewerID, sessionID uuid.UUID) (ReviewItem, error)
	ReviewDocument(ctx context.Context, reviewerID, sessionID, documentID uuid.UUID) (Document, error)
	Decide(ctx context.Context, reviewerID, sessionID uuid.UUID, action Action, reason DecisionReason) (Session, error)
	AutoApprove(ctx context.Context, accountID, sessionID uuid.UUID) (Session, error)
}

// processingDeadline keeps submit inside the main API's 30-second response
// limit. A slower check ends as a processing error, which goes to a person.
const processingDeadline = 20 * time.Second

type Service struct {
	store       Store
	objects     Objects
	reader      Reader
	faces       FaceComparer
	faceStates  []string
	autoApprove bool
	cleanup     func()
	now         func() time.Time
}

func (service *Service) WithCleanup(cleanup func()) *Service {
	service.cleanup = cleanup
	return service
}

func (service *Service) eraseNow() {
	if service.cleanup != nil {
		service.cleanup()
	}
}

func (service *Service) WithAutoApprove(on bool) *Service {
	service.autoApprove = on
	return service
}

func (service *Service) WithFaceComparer(faces FaceComparer, states []string) *Service {
	service.faces = faces
	service.faceStates = states
	return service
}

func (service *Service) Requirements(state string) Requirements {
	if service.faces == nil {
		return Requirements{PolicyVersion: PolicyVersion}
	}
	requirements := Requirements{PolicyVersion: PolicyVersion, AskState: true}
	if slices.Contains(service.faceStates, state) {
		requirements.SelfiePolicyVersion = BiometricPolicyVersion
	}
	return requirements
}

func (service *Service) offers(policyVersion, state string) bool {
	offered := service.Requirements(state)
	return policyVersion != "" && (policyVersion == offered.PolicyVersion || policyVersion == offered.SelfiePolicyVersion)
}

func (service *Service) comparesFaces(session Session) bool {
	return service.faces != nil && session.PolicyVersion == BiometricPolicyVersion
}

func (service *Service) described(session Session, err error) (Session, error) {
	if err == nil {
		session.SelfieRequired = service.comparesFaces(session)
	}
	return session, err
}

func NewService(store Store, objects Objects, reader Reader) *Service {
	return &Service{store: store, objects: objects, reader: reader, now: time.Now}
}

func (service *Service) Start(ctx context.Context, accountID uuid.UUID, consented bool, policyVersion, state string) (Started, error) {
	if !consented {
		return Started{}, ErrConsentRequired
	}
	if !service.offers(policyVersion, state) {
		return Started{}, ErrPolicyOutdated
	}
	started, err := service.store.Start(ctx, accountID, policyVersion)
	if err == nil {
		started.Session, err = service.described(started.Session, nil)
	}
	return started, err
}

func (service *Service) Claim(ctx context.Context, accountID uuid.UUID, token string) (Session, error) {
	if token == "" || len(token) > 128 {
		return Session{}, ErrHandoffInvalid
	}
	return service.described(service.store.Claim(ctx, accountID, token))
}

func (service *Service) Status(ctx context.Context, accountID, sessionID uuid.UUID) (Session, error) {
	return service.described(service.store.Session(ctx, accountID, sessionID))
}

func (service *Service) Latest(ctx context.Context, accountID uuid.UUID) (Session, error) {
	return service.described(service.store.Latest(ctx, accountID))
}

func documentKey(sessionID, documentID uuid.UUID) string {
	return "identity/" + sessionID.String() + "/" + documentID.String() + ".jpg"
}

// Upload stores one photo. issuer is the person's answer about a license or
// state ID (barcode_law.go): passport-only states refuse license photos
// before anything is stored, and the back of the card is refused when its
// barcode won't be read.
func (service *Service) Upload(ctx context.Context, accountID, sessionID uuid.UUID, kind DocumentType, side Side, data []byte, issuer ...Issuer) (Session, Quality, error) {
	if service.objects == nil {
		return Session{}, Quality{}, ErrStorageNotSetUp
	}
	if !kind.Valid() {
		return Session{}, Quality{}, ErrUnknownDocument
	}
	if isLicense(kind) && len(issuer) > 0 {
		if issuer[0].passportOnly() {
			return Session{}, Quality{}, ErrPassportOnly
		}
		if side == SideBack && !issuer[0].barcodeAllowed() {
			return Session{}, Quality{}, ErrWrongSide
		}
	}
	if side == SideSelfie {
		if err := service.allowSelfie(ctx, accountID, sessionID); err != nil {
			return Session{}, Quality{}, err
		}
	} else if !side.fits(kind) {
		return Session{}, Quality{}, ErrWrongSide
	}
	accepted, err := Accept(data)
	if err != nil {
		return Session{}, Quality{}, err
	}
	document := Document{
		ID: uuid.New(), Side: side, SizeBytes: len(accepted.JPEG),
		Width: accepted.Quality.Width, Height: accepted.Quality.Height, Quality: accepted.Quality,
	}
	document.ObjectKey = documentKey(sessionID, document.ID)
	if err := service.objects.Write(ctx, document.ObjectKey, "image/jpeg", accepted.JPEG); err != nil {
		return Session{}, Quality{}, fmt.Errorf("store document: %w", err)
	}
	replaced, err := service.store.SaveDocument(ctx, accountID, sessionID, kind, document)
	if err != nil {
		service.remove(ctx, document.ObjectKey)
		return Session{}, Quality{}, err
	}
	if replaced != "" {
		service.remove(ctx, replaced)
	}
	session, err := service.Status(ctx, accountID, sessionID)
	return session, accepted.Quality, err
}

func (service *Service) allowSelfie(ctx context.Context, accountID, sessionID uuid.UUID) error {
	if service.faces == nil {
		return ErrSideNotOffered
	}
	session, err := service.store.Session(ctx, accountID, sessionID)
	if err != nil {
		return err
	}
	if !service.comparesFaces(session) {
		return ErrBiometricConsent
	}
	return nil
}

func (service *Service) requireSelfie(ctx context.Context, accountID, sessionID uuid.UUID) error {
	if service.faces == nil {
		return nil
	}
	session, err := service.store.Session(ctx, accountID, sessionID)
	if err != nil {
		return err
	}
	open := session.State == StateAwaitingDocument || session.State == StateDocumentReceived
	if open && service.comparesFaces(session) && !slices.Contains(session.SidesUploaded, SideSelfie) {
		return ErrSelfieMissing
	}
	return nil
}

func (service *Service) Submit(ctx context.Context, accountID, sessionID uuid.UUID, issuer ...Issuer) (Session, error) {
	var declared Issuer
	if len(issuer) > 0 {
		declared = issuer[0]
	}
	ctx = withIssuer(ctx, declared)
	if err := service.requireSelfie(ctx, accountID, sessionID); err != nil {
		return Session{}, err
	}
	session, documents, started, err := service.store.Submit(ctx, accountID, sessionID)
	if err != nil || !started {
		return service.described(session, err)
	}
	ctx, cancel := context.WithTimeout(ctx, processingDeadline)
	defer cancel()
	outcome, licenseState, err := service.process(ctx, session.DocumentType, documents, declared)
	action := ActionProcessed
	if err != nil {
		slog.Warn("ID check processing failed; sending to manual review", "session_id", sessionID, "error_kind", errorKind(err))
		action = ActionProcessError
		outcome = Outcome{Assurance: AssuranceDocumentReceived, Reasons: []ReviewReason{ReasonProcessingError}, Signals: map[string]any{}}
	}
	if service.comparesFaces(session) {
		outcome = withFaceComparison(outcome, service.faceOutcome(ctx, session.DocumentType, licenseState, documents))
	}
	saveCtx, cancelSave := context.WithTimeout(context.WithoutCancel(ctx), 15*time.Second)
	defer cancelSave()
	recorded, err := service.store.RecordOutcome(saveCtx, accountID, sessionID, action, outcome)
	if err == nil && service.autoApprove && action == ActionProcessed && outcome.CleanMatch() {
		approved, approveErr := service.store.AutoApprove(saveCtx, accountID, sessionID)
		if approveErr != nil {
			slog.Warn("ID check could not be approved automatically; left for review", "session_id", sessionID, "error_kind", errorKind(approveErr))
		} else {
			recorded = approved
		}
	}
	if err == nil && recorded.State.Terminal() {
		service.eraseNow()
	}
	return service.described(recorded, err)
}

func (service *Service) process(ctx context.Context, kind DocumentType, documents []Document, issuer Issuer) (Outcome, string, error) {
	if service.objects == nil || service.reader == nil {
		return Outcome{}, "", ErrStorageNotSetUp
	}
	qualities := make([]Quality, 0, len(documents))
	photos := map[Side][]byte{}
	for _, document := range documents {
		if document.Deleted || document.Side == SideSelfie {
			continue
		}
		qualities = append(qualities, document.Quality)
		data, err := service.objects.Read(ctx, document.ObjectKey, MaxUploadBytes)
		if err != nil {
			return Outcome{}, "", fmt.Errorf("read document: %w", err)
		}
		photos[document.Side] = data
	}
	var license LicenseFacts
	var passport PassportFacts
	var err error
	barcodeWithheld := false
	switch kind {
	case DriversLicense, StateID:
		if issuer.barcodeAllowed() && len(photos[SideBack]) > 0 {
			license, err = service.reader.ReadLicense(ctx, photos[SideBack])
		}
		if !issuer.barcodeAllowed() || (license.Read && !barcodeScanAllowed(license.Jurisdiction)) {
			// A state that restricts scanning: nothing read is used.
			license, err = LicenseFacts{}, nil
			barcodeWithheld = true
		}
	case Passport:
		passport, err = service.reader.ReadPassport(ctx, photos[SidePassport])
	}
	if err != nil && !errors.Is(err, ErrUnreadable) {
		return Outcome{}, "", err
	}
	outcome := Assess(kind, qualities, license, passport, service.now()).withNameCheck(kind, license, passport, accountNameFrom(ctx))
	if barcodeWithheld {
		outcome.Signals["barcode_not_scanned"] = "issuing_state_law"
	}
	// A withheld barcode names no state, so no face is measured on it.
	return outcome, usState(license), nil
}

// ErrUnreadable is what a Reader returns when the photo has no readable
// barcode or MRZ. It leads to manual review, not to a processing error.
var ErrUnreadable = errors.New("no machine-readable data found")

func (service *Service) Cancel(ctx context.Context, accountID, sessionID uuid.UUID) (Session, error) {
	session, err := service.described(service.store.Cancel(ctx, accountID, sessionID))
	if err == nil {
		service.eraseNow()
	}
	return session, err
}

func (service *Service) ReviewQueue(ctx context.Context, reviewerID uuid.UUID, limit int) ([]Session, error) {
	return service.store.ReviewQueue(ctx, reviewerID, limit)
}

func (service *Service) ReviewItem(ctx context.Context, reviewerID, sessionID uuid.UUID) (ReviewItem, error) {
	item, err := service.store.ReviewItem(ctx, reviewerID, sessionID)
	if err == nil {
		item.Session, err = service.described(item.Session, nil)
	}
	return item, err
}

// ReviewPhoto returns one document photo to a reviewer. Every view is audited.
func (service *Service) ReviewPhoto(ctx context.Context, reviewerID, sessionID, documentID uuid.UUID) ([]byte, error) {
	if service.objects == nil {
		return nil, ErrStorageNotSetUp
	}
	document, err := service.store.ReviewDocument(ctx, reviewerID, sessionID, documentID)
	if err != nil {
		return nil, err
	}
	return service.objects.Read(ctx, document.ObjectKey, MaxUploadBytes)
}

func (service *Service) Decide(ctx context.Context, reviewerID, sessionID uuid.UUID, action Action, reason DecisionReason) (Session, error) {
	session, err := service.store.Decide(ctx, reviewerID, sessionID, action, reason)
	if err == nil {
		service.eraseNow()
	}
	return session, err
}

// LegalHolder is implemented by stores that support legal holds.
type LegalHolder interface {
	SetLegalHold(ctx context.Context, reviewerID, sessionID uuid.UUID, hold bool, reason string) error
}

// SetLegalHold keeps (or stops keeping) a session's photos past the normal
// deletion, for counsel or an investigation.
func (service *Service) SetLegalHold(ctx context.Context, reviewerID, sessionID uuid.UUID, hold bool, reason string) error {
	holder, ok := service.store.(LegalHolder)
	if !ok {
		return ErrServiceDisabled
	}
	if hold && (reason == "" || len(reason) > 200) {
		return ErrDecisionReason
	}
	return holder.SetLegalHold(ctx, reviewerID, sessionID, hold, reason)
}

func (service *Service) remove(ctx context.Context, key string) {
	if err := service.objects.Remove(context.WithoutCancel(ctx), key); err != nil {
		// No database row points at this key any more, so the worker won't
		// retry it. The bucket's lifecycle rule (expire identity/ objects
		// after 30 days, docs/identity/RAILWAY_DEPLOYMENT.md) is the backstop.
		slog.Warn("Could not delete a replaced ID photo", "error_kind", errorKind(err))
	}
}

// errorKind logs the type of an error, not its text, which could echo
// document contents from a reader.
func errorKind(err error) string {
	for {
		inner := errors.Unwrap(err)
		if inner == nil {
			return fmt.Sprintf("%T", err)
		}
		err = inner
	}
}
