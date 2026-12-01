package identity

import (
	"bytes"
	"context"
	"errors"
	"image"
	"image/color"
	"image/jpeg"
	"os"
	"sync"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/verification"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

// memoryObjects is a stand-in for the private bucket.
type memoryObjects struct {
	mu      sync.Mutex
	objects map[string][]byte
}

func newMemoryObjects() *memoryObjects { return &memoryObjects{objects: map[string][]byte{}} }

func (store *memoryObjects) Write(_ context.Context, key, _ string, data []byte) error {
	store.mu.Lock()
	defer store.mu.Unlock()
	store.objects[key] = append([]byte(nil), data...)
	return nil
}

func (store *memoryObjects) Read(_ context.Context, key string, _ int64) ([]byte, error) {
	store.mu.Lock()
	defer store.mu.Unlock()
	data, ok := store.objects[key]
	if !ok {
		return nil, errors.New("no such object")
	}
	return data, nil
}

func (store *memoryObjects) Remove(_ context.Context, key string) error {
	store.mu.Lock()
	defer store.mu.Unlock()
	delete(store.objects, key)
	return nil
}

func (store *memoryObjects) count() int {
	store.mu.Lock()
	defer store.mu.Unlock()
	return len(store.objects)
}

// scriptedReader returns fixed facts, or an error to test failing closed.
type scriptedReader struct {
	license  LicenseFacts
	passport PassportFacts
	err      error
}

func (reader scriptedReader) ReadLicense(context.Context, []byte) (LicenseFacts, error) {
	return reader.license, reader.err
}

func (reader scriptedReader) ReadPassport(context.Context, []byte) (PassportFacts, error) {
	return reader.passport, reader.err
}

// syntheticPhoto is a plain gradient: no document, no person.
func syntheticPhoto(t *testing.T) []byte {
	t.Helper()
	img := image.NewRGBA(image.Rect(0, 0, 1000, 700))
	for y := 0; y < 700; y++ {
		for x := 0; x < 1000; x++ {
			shade := uint8((x*7 + y*3) % 200)
			img.Set(x, y, color.RGBA{shade, shade, uint8(255 - int(shade)), 255})
		}
	}
	var out bytes.Buffer
	if err := jpeg.Encode(&out, img, &jpeg.Options{Quality: 85}); err != nil {
		t.Fatal(err)
	}
	return out.Bytes()
}

type fixture struct {
	ctx     context.Context
	pool    *pgxpool.Pool
	admin   *pgx.Conn
	store   *PostgresStore
	objects *memoryObjects
}

func newFixture(t *testing.T) fixture {
	t.Helper()
	appURL, superURL := os.Getenv("TEST_DATABASE_URL"), os.Getenv("TEST_SUPERUSER_DATABASE_URL")
	if appURL == "" || superURL == "" {
		t.Skip("set TEST_DATABASE_URL and TEST_SUPERUSER_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	t.Cleanup(cancel)
	pool, err := pgxpool.New(ctx, appURL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(pool.Close)
	admin, err := pgx.Connect(ctx, superURL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = admin.Close(context.Background()) })
	return fixture{ctx: ctx, pool: pool, admin: admin, store: NewPostgresStore(pool), objects: newMemoryObjects()}
}

func (f fixture) accounts(t *testing.T, count int) []uuid.UUID {
	t.Helper()
	ids := make([]uuid.UUID, count)
	for i := range ids {
		ids[i] = uuid.New()
	}
	dbtest.SignUp(t, f.ctx, f.pool, ids...)
	return ids
}

func (f fixture) makeAdmin(t *testing.T, accountID uuid.UUID) {
	t.Helper()
	if _, err := f.admin.Exec(f.ctx, `INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)`,
		accountID, accountID.String()+"@team.test"); err != nil {
		t.Fatal(err)
	}
	// Other packages' tests alert every admin, so don't leave test admins behind.
	t.Cleanup(func() {
		_, _ = f.admin.Exec(context.Background(), `DELETE FROM app.admin_accounts WHERE account_id = $1`, accountID)
	})
}

func (f fixture) passedVerification(t *testing.T, accountID uuid.UUID) bool {
	t.Helper()
	var passed bool
	if err := f.admin.QueryRow(f.ctx, `SELECT EXISTS (SELECT 1 FROM app.identity_verifications
		WHERE account_id = $1 AND status = 'completed' AND revoked_at IS NULL
		  AND (review_state IS NULL OR review_state = 'cleared'))`, accountID).Scan(&passed); err != nil {
		t.Fatal(err)
	}
	return passed
}

func TestNativeIdentityCheckAgainstPostgres(t *testing.T) {
	f := newFixture(t)
	ids := f.accounts(t, 3)
	guest, stranger, reviewer := ids[0], ids[1], ids[2]
	f.makeAdmin(t, reviewer)
	goodLicense := LicenseFacts{Read: true, ExpiresOn: time.Now().AddDate(2, 0, 0), BirthDate: time.Date(1991, 3, 4, 0, 0, 0, 0, time.UTC), Jurisdiction: "IL", Country: "USA"}
	service := NewService(f.store, f.objects, scriptedReader{license: goodLicense})
	photo := syntheticPhoto(t)

	t.Run("consent and the current policy version are required", func(t *testing.T) {
		if _, err := service.Start(f.ctx, guest, false, PolicyVersion, ""); !errors.Is(err, ErrConsentRequired) {
			t.Fatalf("err = %v", err)
		}
		if _, err := service.Start(f.ctx, guest, true, "old-terms", ""); !errors.Is(err, ErrPolicyOutdated) {
			t.Fatalf("err = %v", err)
		}
	})

	started, err := service.Start(f.ctx, guest, true, PolicyVersion, "")
	if err != nil {
		t.Fatal(err)
	}
	session := started.Session

	t.Run("the token is stored only as a hash", func(t *testing.T) {
		var stored []byte
		if err := f.admin.QueryRow(f.ctx, `SELECT token_hash FROM app.identity_handoffs WHERE session_id = $1`, session.ID).Scan(&stored); err != nil {
			t.Fatal(err)
		}
		if bytes.Contains(stored, []byte(started.HandoffToken)) || !bytes.Equal(stored, HashHandoffToken(started.HandoffToken)) {
			t.Fatal("handoff token stored in a recoverable form")
		}
	})

	t.Run("another account can't redeem the QR token", func(t *testing.T) {
		if _, err := service.Claim(f.ctx, stranger, started.HandoffToken); !errors.Is(err, ErrHandoffInvalid) {
			t.Fatalf("stranger claim err = %v", err)
		}
	})

	t.Run("the phone redeems the token once", func(t *testing.T) {
		claimed, err := service.Claim(f.ctx, guest, started.HandoffToken)
		if err != nil || !claimed.PhoneConnected {
			t.Fatalf("claim = %+v, %v", claimed, err)
		}
		if _, err := service.Claim(f.ctx, guest, started.HandoffToken); !errors.Is(err, ErrHandoffInvalid) {
			t.Fatalf("replay err = %v", err)
		}
	})

	t.Run("another account can't read, upload to or cancel the session", func(t *testing.T) {
		if _, err := service.Status(f.ctx, stranger, session.ID); !errors.Is(err, ErrNotFound) {
			t.Fatalf("status err = %v", err)
		}
		if _, _, err := service.Upload(f.ctx, stranger, session.ID, DriversLicense, SideFront, photo); !errors.Is(err, ErrNotFound) {
			t.Fatalf("upload err = %v", err)
		}
		if _, err := service.Cancel(f.ctx, stranger, session.ID); !errors.Is(err, ErrNotFound) {
			t.Fatalf("cancel err = %v", err)
		}
	})

	t.Run("uploads are validated before storage", func(t *testing.T) {
		if _, _, err := service.Upload(f.ctx, guest, session.ID, DriversLicense, SideFront, []byte("<html><script>")); !errors.Is(err, ErrUnsupportedImage) {
			t.Fatalf("html upload err = %v", err)
		}
		if _, _, err := service.Upload(f.ctx, guest, session.ID, DriversLicense, SidePassport, photo); !errors.Is(err, ErrWrongSide) {
			t.Fatalf("wrong side err = %v", err)
		}
		if f.objects.count() != 0 {
			t.Fatalf("rejected uploads were stored: %d objects", f.objects.count())
		}
	})

	t.Run("submitting needs every side", func(t *testing.T) {
		if _, _, err := service.Upload(f.ctx, guest, session.ID, DriversLicense, SideFront, photo); err != nil {
			t.Fatal(err)
		}
		if _, err := service.Submit(f.ctx, guest, session.ID); !errors.Is(err, ErrSidesMissing) {
			t.Fatalf("err = %v", err)
		}
	})

	t.Run("a retake replaces and deletes the earlier photo", func(t *testing.T) {
		if _, _, err := service.Upload(f.ctx, guest, session.ID, DriversLicense, SideFront, photo); err != nil {
			t.Fatal(err)
		}
		if f.objects.count() != 1 {
			t.Fatalf("objects after retake = %d, want 1", f.objects.count())
		}
		if _, _, err := service.Upload(f.ctx, guest, session.ID, Passport, SidePassport, photo); !errors.Is(err, ErrDocumentChanged) {
			t.Fatalf("switch document err = %v", err)
		}
	})

	t.Run("the account can't mark itself verified in the database", func(t *testing.T) {
		err := db.WithUserTx(f.ctx, f.pool, guest.String(), func(tx pgx.Tx) error {
			_, err := tx.Exec(f.ctx, `UPDATE app.identity_sessions SET state = 'verified' WHERE id = $1`, session.ID)
			return err
		})
		if !IsRefused(err) {
			t.Fatalf("self-verify err = %v", err)
		}
	})

	t.Run("a double submit processes once and lands in manual review", func(t *testing.T) {
		if _, _, err := service.Upload(f.ctx, guest, session.ID, DriversLicense, SideBack, photo); err != nil {
			t.Fatal(err)
		}
		var wait sync.WaitGroup
		results := make([]Session, 2)
		errs := make([]error, 2)
		for i := range 2 {
			wait.Add(1)
			go func() {
				defer wait.Done()
				results[i], errs[i] = service.Submit(f.ctx, guest, session.ID)
			}()
		}
		wait.Wait()
		for i, err := range errs {
			if err != nil {
				t.Fatalf("submit %d: %v", i, err)
			}
		}
		var processed int
		if err := f.admin.QueryRow(f.ctx, `SELECT count(*) FROM app.identity_audit_events WHERE session_id = $1 AND event = 'processed'`, session.ID).Scan(&processed); err != nil {
			t.Fatal(err)
		}
		final, err := service.Status(f.ctx, guest, session.ID)
		if err != nil {
			t.Fatal(err)
		}
		if processed != 1 || final.State != StateManualReview || final.Assurance != AssuranceFormatValidated || final.IssuingRegion != "" || final.DocumentExpires != nil {
			t.Fatalf("processed %d times, final = %+v", processed, final)
		}
		if f.passedVerification(t, guest) {
			t.Fatal("automation alone verified the account")
		}
	})

	t.Run("only an admin who isn't the subject can decide", func(t *testing.T) {
		if _, err := service.ReviewQueue(f.ctx, stranger, 10); !errors.Is(err, ErrNotReviewer) {
			t.Fatalf("non-admin queue err = %v", err)
		}
		if _, err := service.Decide(f.ctx, stranger, session.ID, ActionApprove, DecisionDocumentReviewed); !errors.Is(err, ErrNotReviewer) {
			t.Fatalf("non-admin decide err = %v", err)
		}
		if _, err := service.Decide(f.ctx, reviewer, session.ID, ActionApprove, DecisionExpired); !errors.Is(err, ErrDecisionReason) {
			t.Fatalf("mismatched reason err = %v", err)
		}
	})

	t.Run("reviewing is audited and approval writes a passing verification", func(t *testing.T) {
		item, err := service.ReviewItem(f.ctx, reviewer, session.ID)
		if err != nil || len(item.Documents) != 2 {
			t.Fatalf("review item = %+v, %v", item, err)
		}
		photoBytes, err := service.ReviewPhoto(f.ctx, reviewer, session.ID, item.Documents[0].ID)
		if err != nil || len(photoBytes) == 0 {
			t.Fatalf("review photo: %v", err)
		}
		if _, err := service.ReviewPhoto(f.ctx, stranger, session.ID, item.Documents[0].ID); !errors.Is(err, ErrNotReviewer) {
			t.Fatalf("stranger photo err = %v", err)
		}
		decided, err := service.Decide(f.ctx, reviewer, session.ID, ActionApprove, DecisionDocumentReviewed)
		if err != nil || decided.State != StateVerified {
			t.Fatalf("approve = %+v, %v", decided, err)
		}
		if !f.passedVerification(t, guest) {
			t.Fatal("approval didn't produce a passing identity_verifications row")
		}
		var views int
		if err := f.admin.QueryRow(f.ctx, `SELECT count(*) FROM app.identity_audit_events WHERE session_id = $1 AND actor_id = $2 AND event IN ('review_opened', 'document_viewed')`, session.ID, reviewer).Scan(&views); err != nil {
			t.Fatal(err)
		}
		if views != 2 {
			t.Fatalf("audited reviewer views = %d, want 2", views)
		}
	})

	t.Run("the worker deletes finished photos", func(t *testing.T) {
		candidates, err := f.store.DocumentsToDelete(f.ctx, 50)
		if err != nil {
			t.Fatal(err)
		}
		mine := 0
		for _, candidate := range candidates {
			if candidate.SessionID != session.ID {
				continue
			}
			mine++
			if err := f.objects.Remove(f.ctx, candidate.ObjectKey); err != nil {
				t.Fatal(err)
			}
			if err := f.store.MarkDeleted(f.ctx, candidate.DocumentID); err != nil {
				t.Fatal(err)
			}
		}
		final, err := service.Status(f.ctx, guest, session.ID)
		if err != nil {
			t.Fatal(err)
		}
		if mine != 2 || !final.DocumentsGone || f.objects.count() != 0 {
			t.Fatalf("deleted %d, documents gone %v, objects left %d", mine, final.DocumentsGone, f.objects.count())
		}
	})

	t.Run("revoking clears the passing verification", func(t *testing.T) {
		if _, err := service.Decide(f.ctx, reviewer, session.ID, ActionRevoke, DecisionRevokedByTeam); err != nil {
			t.Fatal(err)
		}
		if f.passedVerification(t, guest) {
			t.Fatal("revoked check still passes")
		}
	})
}

func TestNativeIdentitySelfReviewAndFailClosed(t *testing.T) {
	f := newFixture(t)
	ids := f.accounts(t, 1)
	selfReviewer := ids[0]
	f.makeAdmin(t, selfReviewer)
	service := NewService(f.store, f.objects, scriptedReader{err: errors.New("reader crashed")})
	photo := syntheticPhoto(t)

	started, err := service.Start(f.ctx, selfReviewer, true, PolicyVersion, "")
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.Upload(f.ctx, selfReviewer, started.Session.ID, Passport, SidePassport, photo); err != nil {
		t.Fatal(err)
	}
	final, err := service.Submit(f.ctx, selfReviewer, started.Session.ID)
	if err != nil {
		t.Fatal(err)
	}
	if final.State != StateManualReview || len(final.ReviewReasons) != 1 || final.ReviewReasons[0] != ReasonProcessingError {
		t.Fatalf("a processing failure should go to a person: %+v", final)
	}
	if _, err := service.Decide(f.ctx, selfReviewer, started.Session.ID, ActionApprove, DecisionDocumentReviewed); !errors.Is(err, ErrOwnReview) {
		t.Fatalf("self-approval err = %v", err)
	}
	// Row-level security hides the row from both update rules, so the write
	// matches nothing (or is refused) and the session stays in review.
	err = db.WithUserTx(f.ctx, f.pool, selfReviewer.String(), func(tx pgx.Tx) error {
		_, err := tx.Exec(f.ctx, `UPDATE app.identity_sessions SET state = 'verified', decided_by = $2, decided_at = now() WHERE id = $1`, started.Session.ID, selfReviewer)
		return err
	})
	if err != nil && !IsRefused(err) {
		t.Fatal(err)
	}
	after, err := service.Status(f.ctx, selfReviewer, started.Session.ID)
	if err != nil || after.State != StateManualReview || f.passedVerification(t, selfReviewer) {
		t.Fatalf("an admin approved their own check in the database: %+v, %v", after, err)
	}
}

func TestNativeIdentityExpiredHandoffAndStaleSessions(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	service := NewService(f.store, f.objects, scriptedReader{})
	started, err := service.Start(f.ctx, guest, true, PolicyVersion, "")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.admin.Exec(f.ctx, `UPDATE app.identity_handoffs SET expires_at = now() - interval '1 minute' WHERE session_id = $1`, started.Session.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Claim(f.ctx, guest, started.HandoffToken); !errors.Is(err, ErrHandoffInvalid) {
		t.Fatalf("expired token err = %v", err)
	}
	if _, err := f.admin.Exec(f.ctx, `UPDATE app.identity_sessions SET expires_at = now() - interval '1 minute' WHERE id = $1`, started.Session.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := f.store.CloseStale(f.ctx, DefaultReviewLimit); err != nil {
		t.Fatal(err)
	}
	final, err := service.Status(f.ctx, guest, started.Session.ID)
	if err != nil || final.State != StateExpired {
		t.Fatalf("stale session = %+v, %v", final, err)
	}
}

func (f fixture) sendPassport(t *testing.T, service *Service, account uuid.UUID) Session {
	t.Helper()
	started, err := service.Start(f.ctx, account, true, PolicyVersion, "")
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	if _, _, err := service.Upload(f.ctx, account, started.Session.ID, Passport, SidePassport, syntheticPhoto(t)); err != nil {
		t.Fatalf("upload: %v", err)
	}
	sent, err := service.Submit(f.ctx, account, started.Session.ID)
	if err != nil {
		t.Fatalf("submit: %v", err)
	}
	return sent
}

func TestNativeIdentityVerifiedPersonCanUpdateTheirID(t *testing.T) {
	f := newFixture(t)
	ids := f.accounts(t, 2)
	guest, reviewer := ids[0], ids[1]
	f.makeAdmin(t, reviewer)
	service := NewService(f.store, f.objects, scriptedReader{})
	decide := func(t *testing.T, session Session, action Action, reason DecisionReason) {
		t.Helper()
		if _, err := service.Decide(f.ctx, reviewer, session.ID, action, reason); err != nil {
			t.Fatalf("%s: %v", action, err)
		}
	}
	first := f.sendPassport(t, service, guest)
	decide(t, first, ActionApprove, DecisionDocumentReviewed)

	rejected := f.sendPassport(t, service, guest)
	if !f.passedVerification(t, guest) {
		t.Fatal("sending a new ID dropped the earlier verification")
	}
	decide(t, rejected, ActionReject, DecisionUnreadable)
	if !f.passedVerification(t, guest) {
		t.Fatal("a rejected update dropped the earlier verification")
	}

	updated := f.sendPassport(t, service, guest)
	decide(t, updated, ActionApprove, DecisionDocumentReviewed)
	if !f.passedVerification(t, guest) {
		t.Fatal("an approved update left the guest unverified")
	}

	decide(t, updated, ActionRevoke, DecisionRevokedByTeam)
	if f.passedVerification(t, guest) {
		t.Fatal("revoking the newest check left an earlier one passing")
	}
}

func TestNativeIdentityStuckProcessingGoesToAPerson(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	service := NewService(f.store, f.objects, scriptedReader{})
	started, err := service.Start(f.ctx, guest, true, PolicyVersion, "")
	if err != nil {
		t.Fatal(err)
	}
	// Simulate the service dying after submit, before the result was saved.
	if _, err := f.admin.Exec(f.ctx, `UPDATE app.identity_sessions SET state = 'processing', document_type = 'passport', submitted_at = now() - interval '20 minutes' WHERE id = $1`, started.Session.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := f.store.CloseStale(f.ctx, DefaultReviewLimit); err != nil {
		t.Fatal(err)
	}
	final, err := service.Status(f.ctx, guest, started.Session.ID)
	if err != nil {
		t.Fatal(err)
	}
	if final.State != StateManualReview || len(final.ReviewReasons) != 1 || final.ReviewReasons[0] != ReasonProcessingError {
		t.Fatalf("stuck session = %+v", final)
	}
	if f.passedVerification(t, guest) {
		t.Fatal("a stuck session was verified")
	}
}

func TestNativeIdentityDeletedAccountsLoseTheirPhotos(t *testing.T) {
	f := newFixture(t)
	leaving := f.accounts(t, 1)[0]
	service := NewService(f.store, f.objects, scriptedReader{})
	started, err := service.Start(f.ctx, leaving, true, PolicyVersion, "")
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.Upload(f.ctx, leaving, started.Session.ID, Passport, SidePassport, syntheticPhoto(t)); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Submit(f.ctx, leaving, started.Session.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := f.admin.Exec(f.ctx, `INSERT INTO app.account_deletions (account_id, deleted_at) VALUES ($1, now())`, leaving); err != nil {
		t.Fatal(err)
	}
	if _, err := f.store.CloseStale(f.ctx, DefaultReviewLimit); err != nil {
		t.Fatal(err)
	}
	var state, reason string
	if err := f.admin.QueryRow(f.ctx, `SELECT state, decision_reason FROM app.identity_sessions WHERE id = $1`, started.Session.ID).Scan(&state, &reason); err != nil {
		t.Fatal(err)
	}
	candidates, err := f.store.DocumentsToDelete(f.ctx, 200)
	if err != nil {
		t.Fatal(err)
	}
	queued := false
	for _, candidate := range candidates {
		queued = queued || candidate.SessionID == started.Session.ID
	}
	if state != string(StateRejected) || reason != string(DecisionAccountDeleted) || !queued {
		t.Fatalf("deleted account's session: state %s, reason %s, photo queued for deletion %v", state, reason, queued)
	}
}

func TestNativeIdentityLegalHoldsAndAuditRetention(t *testing.T) {
	f := newFixture(t)
	ids := f.accounts(t, 3)
	guest, stranger, reviewer := ids[0], ids[1], ids[2]
	f.makeAdmin(t, reviewer)
	service := NewService(f.store, f.objects, scriptedReader{})
	started, err := service.Start(f.ctx, guest, true, PolicyVersion, "")
	if err != nil {
		t.Fatal(err)
	}
	sessionID := started.Session.ID
	if _, _, err := service.Upload(f.ctx, guest, sessionID, Passport, SidePassport, syntheticPhoto(t)); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Submit(f.ctx, guest, sessionID); err != nil {
		t.Fatal(err)
	}
	queued := func() bool {
		t.Helper()
		candidates, err := f.store.DocumentsToDelete(f.ctx, 200)
		if err != nil {
			t.Fatal(err)
		}
		for _, candidate := range candidates {
			if candidate.SessionID == sessionID {
				return true
			}
		}
		return false
	}

	if err := service.SetLegalHold(f.ctx, stranger, sessionID, true, "case 1"); !errors.Is(err, ErrNotReviewer) {
		t.Fatalf("non-admin hold err = %v", err)
	}
	if err := service.SetLegalHold(f.ctx, reviewer, sessionID, true, ""); !errors.Is(err, ErrDecisionReason) {
		t.Fatalf("hold without a reason err = %v", err)
	}
	if err := service.SetLegalHold(f.ctx, reviewer, sessionID, true, "Fraud investigation"); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Decide(f.ctx, reviewer, sessionID, ActionReject, DecisionSuspectedTampering); err != nil {
		t.Fatal(err)
	}
	if queued() {
		t.Fatal("a held session's photos were queued for deletion")
	}

	// Old audit events go, except for held sessions.
	if _, err := f.admin.Exec(f.ctx, `INSERT INTO app.identity_audit_events (id, session_id, account_id, event, created_at) VALUES
		($1, $2, $3, 'old_held_event', now() - interval '4 years'), ($4, NULL, $3, 'old_loose_event', now() - interval '4 years')`,
		uuid.New(), sessionID, guest, uuid.New()); err != nil {
		t.Fatal(err)
	}
	if _, err := f.store.PurgeAudit(f.ctx, DefaultAuditRetention); err != nil {
		t.Fatal(err)
	}
	var held, loose int
	if err := f.admin.QueryRow(f.ctx, `SELECT count(*) FILTER (WHERE event = 'old_held_event'), count(*) FILTER (WHERE event = 'old_loose_event' AND account_id = $1)
		FROM app.identity_audit_events`, guest).Scan(&held, &loose); err != nil {
		t.Fatal(err)
	}
	if held != 1 || loose != 0 {
		t.Fatalf("after purge: held-session events %d (want 1), unheld %d (want 0)", held, loose)
	}

	if err := service.SetLegalHold(f.ctx, reviewer, sessionID, false, ""); err != nil {
		t.Fatal(err)
	}
	if !queued() {
		t.Fatal("photos weren't queued for deletion after the hold was released")
	}
	var placed, released int
	if err := f.admin.QueryRow(f.ctx, `SELECT count(*) FILTER (WHERE event = 'legal_hold_placed' AND actor_id = $2), count(*) FILTER (WHERE event = 'legal_hold_released')
		FROM app.identity_audit_events WHERE session_id = $1`, sessionID, reviewer).Scan(&placed, &released); err != nil {
		t.Fatal(err)
	}
	if placed != 1 || released != 1 {
		t.Fatalf("hold audit: placed %d released %d", placed, released)
	}
}

func TestNativeIdentityNoticesReachThePersonAndTheTeam(t *testing.T) {
	f := newFixture(t)
	ids := f.accounts(t, 2)
	guest, reviewer := ids[0], ids[1]
	f.makeAdmin(t, reviewer)
	t.Cleanup(func() {
		_, _ = f.admin.Exec(context.Background(), `DELETE FROM app.notifications WHERE account_id = ANY($1)`, ids)
	})
	service := NewService(f.store, f.objects, scriptedReader{})
	started, err := service.Start(f.ctx, guest, true, PolicyVersion, "")
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.Upload(f.ctx, guest, started.Session.ID, Passport, SidePassport, syntheticPhoto(t)); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Submit(f.ctx, guest, started.Session.ID); err != nil {
		t.Fatal(err)
	}
	queued := func() map[string]string {
		t.Helper()
		rows, err := f.pool.Query(f.ctx, `SELECT account_id, kind FROM app.queue_native_identity_alerts()`)
		if err != nil {
			t.Fatal(err)
		}
		defer rows.Close()
		found := map[string]string{}
		for rows.Next() {
			var account uuid.UUID
			var kind string
			if err := rows.Scan(&account, &kind); err != nil {
				t.Fatal(err)
			}
			if account == guest || account == reviewer {
				found[account.String()] = kind
			}
		}
		return found
	}
	first := queued()
	if first[guest.String()] != "identity_in_review" || first[reviewer.String()] != "native_id_review" {
		t.Fatalf("in review: %v", first)
	}
	if again := queued(); len(again) != 0 {
		t.Fatalf("notices were sent twice: %v", again)
	}
	if _, err := service.Decide(f.ctx, reviewer, started.Session.ID, ActionApprove, DecisionDocumentReviewed); err != nil {
		t.Fatal(err)
	}
	if decided := queued(); decided[guest.String()] != "native_id_result" || len(decided) != 1 {
		t.Fatalf("after approval: %v", decided)
	}
}

func TestNativeIdentityDeletedIDDataCanVerifyAgain(t *testing.T) {
	f := newFixture(t)
	ids := f.accounts(t, 2)
	guest, reviewer := ids[0], ids[1]
	f.makeAdmin(t, reviewer)
	service := NewService(f.store, f.objects, scriptedReader{})
	started, err := service.Start(f.ctx, guest, true, PolicyVersion, "")
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.Upload(f.ctx, guest, started.Session.ID, Passport, SidePassport, syntheticPhoto(t)); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Submit(f.ctx, guest, started.Session.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Decide(f.ctx, reviewer, started.Session.ID, ActionApprove, DecisionDocumentReviewed); err != nil {
		t.Fatal(err)
	}
	if _, err := verification.NewPostgresVerificationStore(f.store.DB).RequestDeletion(f.ctx, guest); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Start(f.ctx, guest, true, PolicyVersion, ""); err != nil {
		t.Fatalf("deleting ID data must allow verifying again: %v", err)
	}
}
