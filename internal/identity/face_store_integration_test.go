package identity

import (
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
)

func validPassport() scriptedReader {
	return scriptedReader{passport: PassportFacts{Read: true, MRZ: MRZ{IssuingState: "CAN", ExpiresOn: time.Now().AddDate(4, 0, 0)}}}
}

func comparing(score float64) scriptedFaces {
	return scriptedFaces{comparison: FaceComparison{Status: FaceCompared, Score: score}}
}

// adult records that the account confirmed a birth date over 18 years ago.
func (f fixture) adult(t *testing.T, accountID uuid.UUID) {
	t.Helper()
	if _, err := f.admin.Exec(f.ctx, `INSERT INTO app.age_confirmations (account_id, date_of_birth) VALUES ($1, '1990-01-02') ON CONFLICT DO NOTHING`, accountID); err != nil {
		t.Fatal(err)
	}
}

func (f fixture) submittedWithSelfie(t *testing.T, service *Service, accountID uuid.UUID) Session {
	t.Helper()
	f.adult(t, accountID)
	started, err := service.StartWithFace(f.ctx, accountID, true, BiometricPolicyVersion, FaceRegions{"MO", "MO"})
	if err != nil {
		t.Fatal(err)
	}
	for _, side := range []Side{SidePassport, SideSelfie} {
		if _, _, err := service.Upload(f.ctx, accountID, started.Session.ID, Passport, side, syntheticPhoto(t)); err != nil {
			t.Fatalf("%s: %v", side, err)
		}
	}
	submitted, err := service.Submit(f.ctx, accountID, started.Session.ID)
	if err != nil {
		t.Fatal(err)
	}
	return submitted
}

func (f fixture) storedScore(t *testing.T, sessionID uuid.UUID) (status *string, score *float64) {
	t.Helper()
	if err := f.admin.QueryRow(f.ctx, `SELECT face_status, face_score::float8 FROM app.identity_sessions WHERE id = $1`, sessionID).Scan(&status, &score); err != nil {
		t.Fatal(err)
	}
	return status, score
}

func (f fixture) cleanUp(t *testing.T) {
	t.Helper()
	if _, err := NewWorker(f.store, f.objects, DefaultReviewLimit).RunOnce(f.ctx); err != nil {
		t.Fatal(err)
	}
}

func (f fixture) photosLeft(t *testing.T, sessionID uuid.UUID) int {
	t.Helper()
	count := 0
	f.objects.mu.Lock()
	defer f.objects.mu.Unlock()
	for key := range f.objects.objects {
		if strings.HasPrefix(key, "identity/"+sessionID.String()+"/") {
			count++
		}
	}
	return count
}

func TestNativeIdentityFaceMatchOnlyHintsToTheReviewer(t *testing.T) {
	f := newFixture(t)
	ids := f.accounts(t, 3)
	matching, differing, reviewer := ids[0], ids[1], ids[2]
	f.makeAdmin(t, reviewer)
	for account, score := range map[uuid.UUID]float64{matching: 0.99, differing: -0.2} {
		service := NewService(f.store, f.objects, validPassport()).WithFaceComparer(comparing(score))
		session := f.submittedWithSelfie(t, service, account)
		if session.State != StateManualReview || session.Assurance != AssuranceSelfieCompared || f.passedVerification(t, account) {
			t.Fatalf("score %v must wait for a person: %+v", score, session)
		}
		body, err := json.Marshal(session)
		if err != nil || strings.Contains(string(body), "score") || strings.Contains(string(body), "face") {
			t.Fatalf("the person's own view carries the comparison: %s", body)
		}
		if !session.SelfieRequired || !slices.Contains(session.SidesUploaded, SideSelfie) || len(session.ReviewReasons) != 0 {
			t.Fatalf("session = %+v", session)
		}
		item, err := service.ReviewItem(f.ctx, reviewer, session.ID)
		if err != nil || item.FaceMatch == nil || item.FaceMatch.Score == nil || *item.FaceMatch.Score != score ||
			item.FaceMatch.Status != FaceCompared || item.FaceMatch.SuggestedThreshold != SuggestedFaceThreshold {
			t.Fatalf("review = %+v, %v", item.FaceMatch, err)
		}
		selfie := slices.IndexFunc(item.Documents, func(document Document) bool { return document.Side == SideSelfie })
		if selfie < 0 {
			t.Fatal("the reviewer can't see the selfie")
		}
		if photo, err := service.ReviewPhoto(f.ctx, reviewer, session.ID, item.Documents[selfie].ID); err != nil || len(photo) == 0 {
			t.Fatalf("selfie view: %v", err)
		}
		var audited int
		if err := f.admin.QueryRow(f.ctx, `SELECT count(*) FROM app.identity_audit_events WHERE session_id = $1 AND event = 'document_viewed' AND detail = 'selfie'`, session.ID).Scan(&audited); err != nil || audited != 1 {
			t.Fatalf("selfie views audited: %d, %v", audited, err)
		}
		if _, stored := f.storedScore(t, session.ID); stored == nil || *stored != score {
			t.Fatalf("the reviewer's score = %v", stored)
		}
		if _, err := service.Decide(f.ctx, reviewer, session.ID, ActionApprove, DecisionDocumentReviewed); err != nil {
			t.Fatalf("the reviewer decides whatever the score: %v", err)
		}
		f.cleanUp(t)
		if left := f.photosLeft(t, session.ID); left != 0 {
			t.Fatalf("%d photos kept after the decision", left)
		}
		if status, stored := f.storedScore(t, session.ID); status != nil || stored != nil {
			t.Fatalf("face result kept after the decision: %v, %v", status, stored)
		}
	}
}

func TestNativeIdentityFaceFailureKeepsTheDocumentResult(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	service := NewService(f.store, f.objects, validPassport()).WithFaceComparer(scriptedFaces{crash: true})
	session := f.submittedWithSelfie(t, service, guest)
	if session.State != StateManualReview || session.Assurance != AssuranceFormatValidated || len(session.ReviewReasons) != 0 {
		t.Fatalf("session = %+v", session)
	}
	if status, score := f.storedScore(t, session.ID); status == nil || *status != string(FaceMatchUnavailable) || score != nil {
		t.Fatalf("stored %v, %v", status, score)
	}
}

func TestNativeIdentitySelfieNeedsTheBiometricConsent(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	off := NewService(f.store, f.objects, validPassport())
	on := NewService(f.store, f.objects, validPassport()).WithFaceComparer(comparing(0.8))

	older, err := off.Start(f.ctx, guest, true, PolicyVersion)
	if err != nil || older.Session.SelfieRequired {
		t.Fatalf("flag off start: %+v, %v", older.Session, err)
	}
	sessionID := older.Session.ID
	if _, _, err := off.Upload(f.ctx, guest, sessionID, Passport, SideSelfie, syntheticPhoto(t)); !errors.Is(err, ErrSideNotOffered) {
		t.Fatalf("flag off selfie: %v", err)
	}
	if _, _, err := on.Upload(f.ctx, guest, sessionID, Passport, SideSelfie, syntheticPhoto(t)); !errors.Is(err, ErrBiometricConsent) {
		t.Fatalf("selfie on a document-only consent: %v", err)
	}
	document := Document{ID: uuid.New(), Side: SideSelfie, SizeBytes: 1, Width: 700, Height: 700}
	document.ObjectKey = documentKey(sessionID, document.ID)
	if _, err := f.store.SaveDocument(f.ctx, guest, sessionID, Passport, document); !errors.Is(err, ErrBiometricConsent) {
		t.Fatalf("store accepted a selfie without consent: %v", err)
	}
	asOwner := func(statement string, arguments ...any) error {
		return db.WithUserTx(f.ctx, f.pool, guest.String(), func(tx pgx.Tx) error {
			_, err := tx.Exec(f.ctx, statement, arguments...)
			return err
		})
	}
	if err := asOwner(`INSERT INTO app.identity_documents (id, session_id, account_id, side, object_key, size_bytes, width, height)
		VALUES ($1, $2, $3, 'selfie', $4, 1, 700, 700)`, document.ID, sessionID, guest, document.ObjectKey); !IsRefused(err) {
		t.Fatalf("the database accepted a selfie without consent: %v", err)
	}
	if err := asOwner(`UPDATE app.identity_sessions SET face_status = 'compared', face_score = 1 WHERE id = $1`, sessionID); err == nil {
		t.Fatal("the database accepted a face score without consent")
	}
	if left := f.photosLeft(t, sessionID); left != 0 {
		t.Fatalf("%d refused photos stored", left)
	}

	if _, _, err := on.Upload(f.ctx, guest, sessionID, Passport, SidePassport, syntheticPhoto(t)); err != nil {
		t.Fatal(err)
	}
	submitted, err := on.Submit(f.ctx, guest, sessionID)
	if err != nil || submitted.State != StateManualReview || submitted.Assurance != AssuranceFormatValidated {
		t.Fatalf("a check begun without biometric consent finishes without a selfie: %+v, %v", submitted, err)
	}
	if status, _ := f.storedScore(t, sessionID); status != nil {
		t.Fatalf("compared without consent: %s", *status)
	}
}

func TestNativeIdentitySelfieIsRequiredAndTheFlagCanBeTurnedOffMidway(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	var compared [2][]byte
	faces := comparing(0.8)
	faces.seen = &compared
	on := NewService(f.store, f.objects, validPassport()).WithFaceComparer(faces)
	f.adult(t, guest)
	started, err := on.StartWithFace(f.ctx, guest, true, BiometricPolicyVersion, FaceRegions{"MO", "MO"})
	if err != nil || !started.Session.SelfieRequired {
		t.Fatalf("start: %+v, %v", started.Session, err)
	}
	if _, _, err := on.Upload(f.ctx, guest, started.Session.ID, Passport, SidePassport, syntheticPhoto(t)); err != nil {
		t.Fatal(err)
	}
	if _, err := on.Submit(f.ctx, guest, started.Session.ID); !errors.Is(err, ErrSelfieMissing) {
		t.Fatalf("submit without a selfie: %v", err)
	}
	off := NewService(f.store, f.objects, validPassport())
	submitted, err := off.Submit(f.ctx, guest, started.Session.ID)
	if err != nil || submitted.State != StateManualReview || submitted.SelfieRequired || compared[0] != nil {
		t.Fatalf("flag turned off: %+v, %v", submitted, err)
	}
	if status, _ := f.storedScore(t, started.Session.ID); status != nil {
		t.Fatalf("compared with the flag off: %s", *status)
	}
}

func TestNativeIdentitySelfieFollowsHoldsAndAccountDeletion(t *testing.T) {
	f := newFixture(t)
	ids := f.accounts(t, 2)
	leaving, reviewer := ids[0], ids[1]
	f.makeAdmin(t, reviewer)
	service := NewService(f.store, f.objects, validPassport()).WithFaceComparer(comparing(0.7))
	session := f.submittedWithSelfie(t, service, leaving)
	if err := service.SetLegalHold(f.ctx, reviewer, session.ID, true, "counsel request"); err != nil {
		t.Fatal(err)
	}
	if _, err := f.admin.Exec(f.ctx, `INSERT INTO app.account_deletions (account_id, deleted_at) VALUES ($1, now())`, leaving); err != nil {
		t.Fatal(err)
	}
	f.cleanUp(t)
	if left := f.photosLeft(t, session.ID); left != 2 {
		t.Fatalf("a held check kept %d of 2 photos", left)
	}
	if _, score := f.storedScore(t, session.ID); score == nil {
		t.Fatal("a held score was erased")
	}
	if err := service.SetLegalHold(f.ctx, reviewer, session.ID, false, ""); err != nil {
		t.Fatal(err)
	}
	f.cleanUp(t)
	if left := f.photosLeft(t, session.ID); left != 0 {
		t.Fatalf("%d photos kept after account deletion", left)
	}
	if status, score := f.storedScore(t, session.ID); status != nil || score != nil {
		t.Fatalf("score kept after account deletion: %v, %v", status, score)
	}
}

// BIPA 740 ILCS 14/15(a): destroy once the purpose is satisfied. The score's
// only purpose is the reviewer's decision.
func TestNativeIdentityFaceScoresAreErasedOnceDecided(t *testing.T) {
	f := newFixture(t)
	ids := f.accounts(t, 2)
	guest, reviewer := ids[0], ids[1]
	f.makeAdmin(t, reviewer)
	service := NewService(f.store, f.objects, validPassport()).WithFaceComparer(comparing(0.7))
	session := f.submittedWithSelfie(t, service, guest)
	if _, err := service.Decide(f.ctx, reviewer, session.ID, ActionReject, DecisionMismatch); err != nil {
		t.Fatal(err)
	}
	f.cleanUp(t)
	if status, score := f.storedScore(t, session.ID); status != nil || score != nil {
		t.Fatalf("score kept after the decision: %v, %v", status, score)
	}
}

func TestSelfieUploadWithTheFlagOffAnswersAsBefore(t *testing.T) {
	verifier, err := NewVerifier(testSecret)
	if err != nil {
		t.Fatal(err)
	}
	routes := NewHTTPHandler(NewService(nil, newMemoryObjects(), nil), verifier, nil).Routes()
	call := func(method, path string, body []byte) *httptest.ResponseRecorder {
		t.Helper()
		recorder := httptest.NewRecorder()
		routes.ServeHTTP(recorder, signedRequest(t, testSecret, method, path, uuid.New(), body))
		return recorder
	}
	upload := call(http.MethodPut, "/internal/v1/sessions/"+uuid.NewString()+"/documents/selfie?document_type=passport", syntheticPhoto(t))
	if upload.Code != http.StatusUnprocessableEntity || strings.TrimSpace(upload.Body.String()) != `{"error":"choose a document type and side"}` {
		t.Errorf("selfie: %d %s", upload.Code, upload.Body.String())
	}
	requirements := call(http.MethodGet, "/internal/v1/requirements", nil)
	if requirements.Code != http.StatusOK || strings.TrimSpace(requirements.Body.String()) != `{"policy_version":"`+PolicyVersion+`","selfie_required":false}` {
		t.Errorf("requirements: %d %s", requirements.Code, requirements.Body.String())
	}
}

func TestAnExcludedStatesIDIsNeverComparedAndItsSelfieIsDeletedAtOnce(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	var compared [2][]byte
	faces := comparing(0.9)
	faces.seen = &compared
	illinois := scriptedReader{license: LicenseFacts{Read: true, Jurisdiction: "IL", Country: "USA",
		ExpiresOn: time.Now().AddDate(2, 0, 0), BirthDate: time.Date(1990, 1, 2, 0, 0, 0, 0, time.UTC)}}
	service := NewService(f.store, f.objects, illinois).WithFaceComparer(faces)
	// The person said Missouri, but the license says Illinois: the ID wins.
	f.adult(t, guest)
	started, err := service.StartWithFace(f.ctx, guest, true, BiometricPolicyVersion, FaceRegions{"MO", "MO"})
	if err != nil {
		t.Fatal(err)
	}
	for _, side := range []Side{SideFront, SideBack, SideSelfie} {
		if _, _, err := service.Upload(f.ctx, guest, started.Session.ID, DriversLicense, side, syntheticPhoto(t)); err != nil {
			t.Fatalf("%s: %v", side, err)
		}
	}
	done, err := service.Submit(f.ctx, guest, started.Session.ID)
	if err != nil {
		t.Fatal(err)
	}
	if compared[0] != nil || compared[1] != nil {
		t.Fatal("a face was measured for an Illinois ID")
	}
	if status, score := f.storedScore(t, done.ID); status == nil || *status != string(FaceSkippedRegion) || score != nil {
		t.Fatalf("face result = %v, %v", status, score)
	}
	var selfiesLeft int
	if err := f.admin.QueryRow(f.ctx, `SELECT count(*) FROM app.identity_documents WHERE session_id = $1 AND side = 'selfie' AND deleted_at IS NULL`, done.ID).Scan(&selfiesLeft); err != nil || selfiesLeft != 0 {
		t.Fatalf("%d selfies kept before review, %v", selfiesLeft, err)
	}
}

func TestTheSelfieIsOnlyForConfirmedAdults(t *testing.T) {
	f := newFixture(t)
	ids := f.accounts(t, 2)
	unconfirmed, grownUp := ids[0], ids[1]
	// The database itself refuses a birth date under 18
	// (age_confirmations_date_of_birth_check), so an account is either a
	// confirmed adult or unconfirmed.
	if _, err := f.admin.Exec(f.ctx, `INSERT INTO app.age_confirmations (account_id, date_of_birth) VALUES ($1, current_date - interval '17 years')`, unconfirmed); err == nil {
		t.Fatal("a minor's birth date was accepted")
	}
	f.adult(t, grownUp)
	service := NewService(f.store, f.objects, validPassport()).WithFaceComparer(comparing(0.8))
	for _, account := range []uuid.UUID{unconfirmed} {
		if _, err := service.StartWithFace(f.ctx, account, true, BiometricPolicyVersion, FaceRegions{"MO", "MO"}); !errors.Is(err, ErrFaceAdultsOnly) {
			t.Fatalf("err = %v", err)
		}
		// The ID-only check stays open to them.
		if _, err := service.Start(f.ctx, account, true, PolicyVersion); err != nil {
			t.Fatalf("ID-only check refused: %v", err)
		}
	}
	if _, err := service.StartWithFace(f.ctx, grownUp, true, BiometricPolicyVersion, FaceRegions{"MO", "MO"}); err != nil {
		t.Fatal(err)
	}
}

// The face models must never touch an image unless the person opted in to
// the selfie: no auto-cropping, no "quality" face detection, nothing on an
// ID-only check, even with the comparison switched on.
func TestFaceModelsNeverRunOnAnIDOnlyCheck(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	var compared [2][]byte
	faces := comparing(0.9)
	faces.seen = &compared
	service := NewService(f.store, f.objects, validPassport()).WithFaceComparer(faces)
	started, err := service.Start(f.ctx, guest, true, PolicyVersion)
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.Upload(f.ctx, guest, started.Session.ID, Passport, SidePassport, syntheticPhoto(t)); err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.Upload(f.ctx, guest, started.Session.ID, Passport, SideSelfie, syntheticPhoto(t)); err == nil {
		t.Fatal("a selfie was accepted without the biometric release")
	}
	done, err := service.Submit(f.ctx, guest, started.Session.ID)
	if err != nil {
		t.Fatal(err)
	}
	if compared[0] != nil || compared[1] != nil {
		t.Fatal("a face model ran on an ID-only check")
	}
	if status, score := f.storedScore(t, done.ID); status != nil || score != nil {
		t.Fatalf("face result stored for an ID-only check: %v, %v", status, score)
	}
}
