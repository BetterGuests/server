package identity

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/BetterGuests/BetterGuests-Server/internal/verification"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"
)

const (
	uniqueViolation       = "23505"
	insufficientPrivilege = "42501"
	maxQueue              = 100
)

// PostgresStore keeps sessions under row-level security: every call runs as
// the account it acts for, so the database refuses cross-account access even
// if the code above it has a bug.
type PostgresStore struct {
	DB  *pgxpool.Pool
	now func() time.Time
}

func NewPostgresStore(pool *pgxpool.Pool) *PostgresStore {
	return &PostgresStore{DB: pool, now: time.Now}
}

const sessionColumns = `s.id, s.account_id, s.state, COALESCE(s.document_type, ''), s.expires_at, s.submitted_at,
	s.assurance, s.review_reasons, COALESCE(s.decision_reason, ''), s.decided_at, s.documents_deleted_at IS NOT NULL,
	s.created_at, COALESCE(s.issuing_country, ''), COALESCE(s.issuing_region, ''), s.document_expires_month,
	COALESCE((SELECT array_agg(d.side ORDER BY d.side) FROM app.identity_documents d WHERE d.session_id = s.id AND d.deleted_at IS NULL), '{}'),
	EXISTS (SELECT 1 FROM app.identity_handoffs h WHERE h.session_id = s.id AND h.used_at IS NOT NULL),
	s.policy_version`

func scanSession(row pgx.Row) (Session, error) {
	var session Session
	var state, assurance, kind, decision string
	var reasons, sides []string
	err := row.Scan(&session.ID, &session.AccountID, &state, &kind, &session.ExpiresAt, &session.SubmittedAt,
		&assurance, &reasons, &decision, &session.DecidedAt, &session.DocumentsGone,
		&session.CreatedAt, &session.IssuingCountry, &session.IssuingRegion, &session.DocumentExpires,
		&sides, &session.PhoneConnected, &session.PolicyVersion)
	if err != nil {
		return Session{}, err
	}
	session.State, session.Assurance = State(state), Assurance(assurance)
	session.DocumentType, session.DecisionReason = DocumentType(kind), DecisionReason(decision)
	session.ReviewReasons = make([]ReviewReason, 0, len(reasons))
	for _, reason := range reasons {
		session.ReviewReasons = append(session.ReviewReasons, ReviewReason(reason))
	}
	session.SidesUploaded = make([]Side, 0, len(sides))
	for _, side := range sides {
		session.SidesUploaded = append(session.SidesUploaded, Side(side))
	}
	return session, nil
}

// nullable stores uuid.Nil as NULL, for audit rows with no session.
func nullable(id uuid.UUID) *uuid.UUID {
	if id == uuid.Nil {
		return nil
	}
	return &id
}

func audit(ctx context.Context, tx pgx.Tx, sessionID, accountID, actorID uuid.UUID, event, detail string) error {
	_, err := tx.Exec(ctx,
		`INSERT INTO app.identity_audit_events (id, session_id, account_id, actor_id, event, detail) VALUES ($1, $2, $3, $4, $5, $6)`,
		uuid.New(), nullable(sessionID), nullable(accountID), nullable(actorID), event, detail)
	if err != nil {
		return fmt.Errorf("audit %s: %w", event, err)
	}
	return nil
}

func lockSession(ctx context.Context, tx pgx.Tx, sessionID uuid.UUID) (Session, error) {
	session, err := scanSession(tx.QueryRow(ctx, `SELECT `+sessionColumns+` FROM app.identity_sessions s WHERE s.id = $1 FOR UPDATE OF s`, sessionID))
	if errors.Is(err, pgx.ErrNoRows) {
		return Session{}, ErrNotFound
	}
	return session, err
}

func readSession(ctx context.Context, tx pgx.Tx, sessionID uuid.UUID) (Session, error) {
	session, err := scanSession(tx.QueryRow(ctx, `SELECT `+sessionColumns+` FROM app.identity_sessions s WHERE s.id = $1`, sessionID))
	if errors.Is(err, pgx.ErrNoRows) {
		return Session{}, ErrNotFound
	}
	return session, err
}

func move(ctx context.Context, tx pgx.Tx, session Session, action Action) (State, error) {
	next, err := Transition(session.State, action)
	if err != nil {
		return session.State, err
	}
	if _, err := tx.Exec(ctx, `UPDATE app.identity_sessions SET state = $2, updated_at = now() WHERE id = $1`, session.ID, string(next)); err != nil {
		return session.State, fmt.Errorf("move session: %w", err)
	}
	return next, nil
}

// Start creates a session and its phone handoff token. Any unfinished
// session (not yet submitted) on the account is cancelled first, so starting
// again on another device just replaces it.
func (store *PostgresStore) Start(ctx context.Context, accountID uuid.UUID, policyVersion string) (Started, error) {
	token, hash, err := NewHandoffToken()
	if err != nil {
		return Started{}, fmt.Errorf("handoff token: %w", err)
	}
	now := store.now().UTC()
	var started Started
	err = db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		var verified bool
		// Only a current approval blocks a new check. After
		// verification.ReverifyAfter the rest of the app asks people to
		// verify again, so they must be able to.
		if err := tx.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM app.identity_sessions
			WHERE account_id = $1 AND state = 'verified' AND decided_at > $2)`,
			accountID, now.Add(-verification.ReverifyAfter)).Scan(&verified); err != nil {
			return err
		}
		if verified {
			return ErrAlreadyVerified
		}
		var busy bool
		if err := tx.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM app.identity_sessions WHERE account_id = $1 AND state IN ('processing', 'manual_review'))`, accountID).Scan(&busy); err != nil {
			return err
		}
		if busy {
			return fmt.Errorf("%w: a submitted check is still being reviewed", ErrInvalidTransition)
		}
		rows, err := tx.Query(ctx, `UPDATE app.identity_sessions SET state = 'cancelled', updated_at = now()
			WHERE account_id = $1 AND state IN ('awaiting_document', 'document_received') RETURNING id`, accountID)
		if err != nil {
			return fmt.Errorf("cancel open sessions: %w", err)
		}
		replaced, err := pgx.CollectRows(rows, pgx.RowTo[uuid.UUID])
		if err != nil {
			return err
		}
		for _, old := range replaced {
			if err := audit(ctx, tx, old, accountID, accountID, "session_replaced", ""); err != nil {
				return err
			}
		}
		sessionID := uuid.New()
		if _, err := tx.Exec(ctx,
			`INSERT INTO app.identity_sessions (id, account_id, state, policy_version, consented_at, expires_at)
			 VALUES ($1, $2, 'awaiting_document', $3, $4, $5)`,
			sessionID, accountID, policyVersion, now, now.Add(SessionLifetime)); err != nil {
			return fmt.Errorf("create session: %w", err)
		}
		started.HandoffUntil = now.Add(HandoffLifetime)
		if _, err := tx.Exec(ctx,
			`INSERT INTO app.identity_handoffs (session_id, account_id, token_hash, expires_at) VALUES ($1, $2, $3, $4)`,
			sessionID, accountID, hash, started.HandoffUntil); err != nil {
			return fmt.Errorf("create handoff: %w", err)
		}
		if err := audit(ctx, tx, sessionID, accountID, accountID, "session_started", "policy "+policyVersion); err != nil {
			return err
		}
		started.Session, err = readSession(ctx, tx, sessionID)
		return err
	})
	if err != nil {
		return Started{}, err
	}
	started.HandoffToken = token
	return started, nil
}

// Claim redeems a handoff token on the phone. The token row is locked, so two
// phones can't both use it; a wrong account is refused and audited.
func (store *PostgresStore) Claim(ctx context.Context, accountID uuid.UUID, token string) (Session, error) {
	now := store.now().UTC()
	var claimed Session
	var refusal error
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		var handoff Handoff
		err := tx.QueryRow(ctx,
			`SELECT session_id, account_id, token_hash, expires_at, used_at FROM app.identity_handoffs WHERE token_hash = $1 FOR UPDATE`,
			HashHandoffToken(token)).Scan(&handoff.SessionID, &handoff.AccountID, &handoff.Hash, &handoff.ExpiresAt, &handoff.UsedAt)
		if errors.Is(err, pgx.ErrNoRows) {
			// RLS hides other accounts' tokens, so a token started on another
			// account also lands here.
			refusal = ErrHandoffInvalid
			return audit(ctx, tx, uuid.Nil, accountID, accountID, "handoff_refused", "unknown or other account")
		}
		if err != nil {
			return fmt.Errorf("read handoff: %w", err)
		}
		if err := handoff.Redeemable(token, accountID, now); err != nil {
			refusal = err
			return audit(ctx, tx, handoff.SessionID, accountID, accountID, "handoff_refused", "expired or used")
		}
		session, err := lockSession(ctx, tx, handoff.SessionID)
		if err != nil {
			return err
		}
		if session.State != StateAwaitingDocument && session.State != StateDocumentReceived {
			refusal = ErrHandoffInvalid
			return nil
		}
		if _, err := tx.Exec(ctx, `UPDATE app.identity_handoffs SET used_at = $2 WHERE session_id = $1`, handoff.SessionID, now); err != nil {
			return fmt.Errorf("use handoff: %w", err)
		}
		if err := audit(ctx, tx, session.ID, accountID, accountID, "phone_connected", ""); err != nil {
			return err
		}
		claimed, err = readSession(ctx, tx, session.ID)
		return err
	})
	if err != nil {
		return Session{}, err
	}
	if refusal != nil {
		return Session{}, refusal
	}
	return claimed, nil
}

// Session returns the account's own session.
func (store *PostgresStore) Session(ctx context.Context, accountID, sessionID uuid.UUID) (Session, error) {
	var found Session
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		var err error
		found, err = readSession(ctx, tx, sessionID)
		if err == nil && found.AccountID != accountID {
			return ErrNotFound // admins read sessions through the review calls only
		}
		return err
	})
	return found, err
}

// Latest returns the account's most recent session, or ErrNotFound.
func (store *PostgresStore) Latest(ctx context.Context, accountID uuid.UUID) (Session, error) {
	var found Session
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		var err error
		found, err = scanSession(tx.QueryRow(ctx, `SELECT `+sessionColumns+` FROM app.identity_sessions s
			WHERE s.account_id = $1 ORDER BY s.created_at DESC LIMIT 1`, accountID))
		if errors.Is(err, pgx.ErrNoRows) {
			return ErrNotFound
		}
		return err
	})
	return found, err
}

func (store *PostgresStore) SaveDocument(ctx context.Context, accountID, sessionID uuid.UUID, kind DocumentType, document Document) (replacedKey string, err error) {
	if !kind.Valid() {
		return "", ErrUnknownDocument
	}
	if document.Side != SideSelfie && !document.Side.fits(kind) {
		return "", ErrWrongSide
	}
	quality, err := json.Marshal(document.Quality)
	if err != nil {
		return "", err
	}
	err = db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		session, err := lockSession(ctx, tx, sessionID)
		if err != nil {
			return err
		}
		if session.AccountID != accountID {
			return ErrNotFound
		}
		if !store.now().Before(session.ExpiresAt) {
			return fmt.Errorf("%w: the session expired", ErrInvalidTransition)
		}
		if document.Side == SideSelfie && session.PolicyVersion != BiometricPolicyVersion {
			return ErrBiometricConsent
		}
		if session.DocumentType != "" && session.DocumentType != kind {
			return ErrDocumentChanged
		}
		if _, err := Transition(session.State, ActionUpload); err != nil {
			return err
		}
		err = tx.QueryRow(ctx, `SELECT object_key FROM app.identity_documents WHERE session_id = $1 AND side = $2 AND deleted_at IS NULL`,
			sessionID, string(document.Side)).Scan(&replacedKey)
		switch {
		case errors.Is(err, pgx.ErrNoRows):
			_, err = tx.Exec(ctx,
				`INSERT INTO app.identity_documents (id, session_id, account_id, side, object_key, size_bytes, width, height, quality)
				 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)`,
				document.ID, sessionID, accountID, string(document.Side), document.ObjectKey, document.SizeBytes,
				document.Width, document.Height, quality)
		case err == nil:
			_, err = tx.Exec(ctx,
				`UPDATE app.identity_documents SET object_key = $3, size_bytes = $4, width = $5, height = $6, quality = $7, created_at = now()
				 WHERE session_id = $1 AND side = $2`,
				sessionID, string(document.Side), document.ObjectKey, document.SizeBytes, document.Width, document.Height, quality)
		}
		if err != nil {
			return fmt.Errorf("save document: %w", err)
		}
		if _, err := tx.Exec(ctx, `UPDATE app.identity_sessions SET document_type = $2, updated_at = now() WHERE id = $1`, sessionID, string(kind)); err != nil {
			return fmt.Errorf("set document type: %w", err)
		}
		if _, err := move(ctx, tx, session, ActionUpload); err != nil {
			return err
		}
		return audit(ctx, tx, sessionID, accountID, accountID, "document_uploaded", string(document.Side))
	})
	if err != nil {
		return "", err
	}
	return replacedKey, nil
}

// Submit locks the session and moves it to processing once every side is
// in. Submitting again while processing or in review returns the session as
// it is, so a double tap can't start two runs; started reports whether this
// call is the one that should process.
func (store *PostgresStore) Submit(ctx context.Context, accountID, sessionID uuid.UUID) (session Session, documents []Document, started bool, err error) {
	err = db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		alreadySent := func() (bool, error) {
			current, err := readSession(ctx, tx, sessionID)
			if err != nil || current.AccountID != accountID {
				return false, ErrNotFound
			}
			session = current
			return current.State == StateProcessing || current.State == StateManualReview, nil
		}
		if sent, err := alreadySent(); err != nil || sent {
			return err
		}
		session, err = lockSession(ctx, tx, sessionID)
		if errors.Is(err, ErrNotFound) {
			// Another submit moved the session on while we waited for the
			// lock; the update rule now hides it from FOR UPDATE.
			if sent, err := alreadySent(); err != nil || sent {
				return err
			}
			return ErrNotFound
		}
		if err != nil {
			return err
		}
		if session.State == StateProcessing || session.State == StateManualReview {
			return nil
		}
		for _, side := range session.DocumentType.Sides() {
			if !slices.Contains(session.SidesUploaded, side) {
				return ErrSidesMissing
			}
		}
		if session.DocumentType == "" {
			return ErrSidesMissing
		}
		if _, err := Transition(session.State, ActionSubmit); err != nil {
			return err
		}
		if _, err := tx.Exec(ctx, `UPDATE app.identity_sessions SET state = 'processing', submitted_at = now(), updated_at = now() WHERE id = $1`, sessionID); err != nil {
			return fmt.Errorf("submit: %w", err)
		}
		if err := audit(ctx, tx, sessionID, accountID, accountID, "submitted", string(session.DocumentType)); err != nil {
			return err
		}
		documents, err = listDocuments(ctx, tx, sessionID)
		if err != nil {
			return err
		}
		started = true
		session, err = readSession(ctx, tx, sessionID)
		return err
	})
	return session, documents, started, err
}

func (store *PostgresStore) RecordOutcome(ctx context.Context, accountID, sessionID uuid.UUID, action Action, outcome Outcome) (Session, error) {
	signals, err := json.Marshal(outcome.Signals)
	if err != nil {
		return Session{}, err
	}
	reasons := make([]string, 0, len(outcome.Reasons))
	for _, reason := range outcome.Reasons {
		reasons = append(reasons, string(reason))
	}
	var updated Session
	err = db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		session, err := lockSession(ctx, tx, sessionID)
		if err != nil {
			return err
		}
		next, err := Transition(session.State, action)
		if err != nil {
			return err
		}
		if err := saveFaceMatch(ctx, tx, sessionID, outcome.Face); err != nil {
			return err
		}
		if _, err := tx.Exec(ctx,
			`UPDATE app.identity_sessions SET state = $2, assurance = $3, review_reasons = $4, signals = $5,
			        issuing_country = NULLIF($6, ''), issuing_region = NULLIF($7, ''), document_expires_month = $8, updated_at = now()
			 WHERE id = $1`,
			sessionID, string(next), string(outcome.Assurance), reasons, signals,
			outcome.IssuingCountry, outcome.IssuingRegion, outcome.DocumentExpires); err != nil {
			return fmt.Errorf("record outcome: %w", err)
		}
		if err := audit(ctx, tx, sessionID, accountID, accountID, "processed", string(outcome.Assurance)); err != nil {
			return err
		}
		updated, err = readSession(ctx, tx, sessionID)
		return err
	})
	return updated, err
}

func saveFaceMatch(ctx context.Context, tx pgx.Tx, sessionID uuid.UUID, match *FaceMatch) error {
	if match == nil {
		return nil
	}
	if _, err := tx.Exec(ctx,
		`UPDATE app.identity_sessions SET face_status = $2, face_score = $3, face_several_in_selfie = $4 WHERE id = $1`,
		sessionID, string(match.Status), match.Score, match.SeveralFacesInSelfie); err != nil {
		return fmt.Errorf("record face comparison: %w", err)
	}
	return nil
}

func readFaceMatch(ctx context.Context, tx pgx.Tx, sessionID uuid.UUID) (*FaceMatch, error) {
	var status *string
	match := FaceMatch{SuggestedThreshold: SuggestedFaceThreshold}
	err := tx.QueryRow(ctx,
		`SELECT face_status, face_score::float8, COALESCE(face_several_in_selfie, false) FROM app.identity_sessions WHERE id = $1`,
		sessionID).Scan(&status, &match.Score, &match.SeveralFacesInSelfie)
	if err != nil {
		return nil, fmt.Errorf("read face comparison: %w", err)
	}
	if status == nil {
		return nil, nil
	}
	match.Status = FaceMatchStatus(*status)
	return &match, nil
}

func (store *PostgresStore) Cancel(ctx context.Context, accountID, sessionID uuid.UUID) (Session, error) {
	var updated Session
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		session, err := lockSession(ctx, tx, sessionID)
		if err != nil {
			return err
		}
		if session.AccountID != accountID {
			return ErrNotFound
		}
		if _, err := move(ctx, tx, session, ActionCancel); err != nil {
			return err
		}
		if err := audit(ctx, tx, sessionID, accountID, accountID, "cancelled", ""); err != nil {
			return err
		}
		updated, err = readSession(ctx, tx, sessionID)
		return err
	})
	return updated, err
}

func listDocuments(ctx context.Context, tx pgx.Tx, sessionID uuid.UUID) ([]Document, error) {
	rows, err := tx.Query(ctx,
		`SELECT id, session_id, side, object_key, size_bytes, width, height, quality, created_at, deleted_at IS NOT NULL
		 FROM app.identity_documents WHERE session_id = $1 ORDER BY side`, sessionID)
	if err != nil {
		return nil, err
	}
	return pgx.CollectRows(rows, func(row pgx.CollectableRow) (Document, error) {
		var document Document
		var side string
		var quality []byte
		err := row.Scan(&document.ID, &document.SessionID, &side, &document.ObjectKey, &document.SizeBytes,
			&document.Width, &document.Height, &quality, &document.CreatedAt, &document.Deleted)
		document.Side = Side(side)
		if err == nil {
			err = json.Unmarshal(quality, &document.Quality)
		}
		return document, err
	})
}

func isAdmin(ctx context.Context, tx pgx.Tx) (bool, error) {
	var admin bool
	err := tx.QueryRow(ctx, `SELECT app.is_admin()`).Scan(&admin)
	return admin, err
}

// ReviewQueue lists sessions waiting for a reviewer, oldest first.
func (store *PostgresStore) ReviewQueue(ctx context.Context, reviewerID uuid.UUID, limit int) ([]Session, error) {
	limit = max(1, min(limit, maxQueue))
	var queue []Session
	err := db.WithUserTx(ctx, store.DB, reviewerID.String(), func(tx pgx.Tx) error {
		admin, err := isAdmin(ctx, tx)
		if err != nil {
			return err
		}
		if !admin {
			return ErrNotReviewer
		}
		rows, err := tx.Query(ctx, `SELECT `+sessionColumns+` FROM app.identity_sessions s
			WHERE s.state = 'manual_review' ORDER BY s.submitted_at LIMIT $1`, limit)
		if err != nil {
			return err
		}
		queue, err = pgx.CollectRows(rows, func(row pgx.CollectableRow) (Session, error) { return scanSession(row) })
		return err
	})
	return queue, err
}

func (store *PostgresStore) ReviewItem(ctx context.Context, reviewerID, sessionID uuid.UUID) (ReviewItem, error) {
	var item ReviewItem
	err := db.WithUserTx(ctx, store.DB, reviewerID.String(), func(tx pgx.Tx) error {
		admin, err := isAdmin(ctx, tx)
		if err != nil {
			return err
		}
		if !admin {
			return ErrNotReviewer
		}
		item.Session, err = readSession(ctx, tx, sessionID)
		if err != nil {
			return err
		}
		if item.Session.AccountID == reviewerID {
			return ErrOwnReview
		}
		item.Documents, err = listDocuments(ctx, tx, sessionID)
		if err != nil {
			return err
		}
		if item.Session.PolicyVersion == BiometricPolicyVersion {
			item.FaceMatch, err = readFaceMatch(ctx, tx, sessionID)
			if err != nil {
				return err
			}
		}
		return audit(ctx, tx, sessionID, item.Session.AccountID, reviewerID, "review_opened", "")
	})
	return item, err
}

// ReviewDocument returns one photo's key for a reviewer, and audits the view.
func (store *PostgresStore) ReviewDocument(ctx context.Context, reviewerID, sessionID, documentID uuid.UUID) (Document, error) {
	var found Document
	err := db.WithUserTx(ctx, store.DB, reviewerID.String(), func(tx pgx.Tx) error {
		admin, err := isAdmin(ctx, tx)
		if err != nil {
			return err
		}
		if !admin {
			return ErrNotReviewer
		}
		session, err := readSession(ctx, tx, sessionID)
		if err != nil {
			return err
		}
		if session.AccountID == reviewerID {
			return ErrOwnReview
		}
		if session.State != StateManualReview {
			return fmt.Errorf("%w: photos can only be viewed while a check waits for review", ErrInvalidTransition)
		}
		documents, err := listDocuments(ctx, tx, sessionID)
		if err != nil {
			return err
		}
		for _, document := range documents {
			if document.ID == documentID {
				if document.Deleted {
					return ErrDocumentsUnloaded
				}
				found = document
				return audit(ctx, tx, sessionID, session.AccountID, reviewerID, "document_viewed", string(document.Side))
			}
		}
		return ErrNotFound
	})
	return found, err
}

// Decide approves or rejects a session in review, or revokes a verified one.
// Approval writes the identity_verifications record (provider "native") in
// the same transaction, so a session is never verified without it.
func (store *PostgresStore) Decide(ctx context.Context, reviewerID, sessionID uuid.UUID, action Action, reason DecisionReason) (Session, error) {
	switch {
	case action == ActionApprove && reason != DecisionDocumentReviewed,
		action == ActionReject && !reason.rejects(),
		action == ActionRevoke && reason != DecisionRevokedByTeam && !reason.rejects(),
		action != ActionApprove && action != ActionReject && action != ActionRevoke:
		return Session{}, ErrDecisionReason
	}
	var decided Session
	err := db.WithUserTx(ctx, store.DB, reviewerID.String(), func(tx pgx.Tx) error {
		admin, err := isAdmin(ctx, tx)
		if err != nil {
			return err
		}
		if !admin {
			return ErrNotReviewer
		}
		current, err := readSession(ctx, tx, sessionID)
		if err != nil {
			return err
		}
		if current.AccountID == reviewerID {
			return ErrOwnReview
		}
		session, err := lockSession(ctx, tx, sessionID)
		if errors.Is(err, ErrNotFound) {
			return fmt.Errorf("%w: %s can't be decided now", ErrInvalidTransition, current.State)
		}
		if err != nil {
			return err
		}
		next, err := Transition(session.State, action)
		if err != nil {
			return err
		}
		if _, err := tx.Exec(ctx,
			`UPDATE app.identity_sessions SET state = $2, decided_by = $3, decided_at = now(), decision_reason = $4, updated_at = now() WHERE id = $1`,
			sessionID, string(next), reviewerID, string(reason)); err != nil {
			return fmt.Errorf("decide: %w", err)
		}
		switch action {
		case ActionApprove:
			if _, err := tx.Exec(ctx, `SELECT app.record_native_verification($1)`, sessionID); err != nil {
				return fmt.Errorf("record verification: %w", err)
			}
		case ActionRevoke:
			if _, err := tx.Exec(ctx, `SELECT app.revoke_native_verification($1)`, sessionID); err != nil {
				return fmt.Errorf("revoke verification: %w", err)
			}
		}
		if err := audit(ctx, tx, sessionID, session.AccountID, reviewerID, "decided_"+string(next), string(reason)); err != nil {
			return err
		}
		decided, err = readSession(ctx, tx, sessionID)
		return err
	})
	return decided, err
}

// CloseStale expires unfinished sessions and closes reviews older than the
// limit. It runs without an account, through a security-definer function.
func (store *PostgresStore) CloseStale(ctx context.Context, reviewLimit time.Duration) (int, error) {
	var closed int
	err := store.DB.QueryRow(ctx, `SELECT app.identity_close_stale_sessions($1)`, reviewLimit).Scan(&closed)
	return closed, err
}

// DeletionCandidate is a stored photo whose session is finished.
type DeletionCandidate struct {
	DocumentID uuid.UUID
	SessionID  uuid.UUID
	ObjectKey  string
}

func (store *PostgresStore) DocumentsToDelete(ctx context.Context, batch int) ([]DeletionCandidate, error) {
	rows, err := store.DB.Query(ctx, `SELECT document_id, session_id, object_key FROM app.identity_documents_to_delete($1)`, batch)
	if err != nil {
		return nil, err
	}
	return pgx.CollectRows(rows, func(row pgx.CollectableRow) (DeletionCandidate, error) {
		var candidate DeletionCandidate
		err := row.Scan(&candidate.DocumentID, &candidate.SessionID, &candidate.ObjectKey)
		return candidate, err
	})
}

func (store *PostgresStore) MarkDeleted(ctx context.Context, documentID uuid.UUID) error {
	_, err := store.DB.Exec(ctx, `SELECT app.mark_identity_document_deleted($1)`, documentID)
	return err
}

func (store *PostgresStore) EraseFaceScores(ctx context.Context) (int, error) {
	var erased int
	err := store.DB.QueryRow(ctx, `SELECT app.identity_erase_face_scores()`).Scan(&erased)
	return erased, err
}

// SetLegalHold places or releases a hold that keeps a session's photos from
// being deleted. Only an admin can; the database checks and audits it.
func (store *PostgresStore) SetLegalHold(ctx context.Context, reviewerID, sessionID uuid.UUID, hold bool, reason string) error {
	return db.WithUserTx(ctx, store.DB, reviewerID.String(), func(tx pgx.Tx) error {
		admin, err := isAdmin(ctx, tx)
		if err != nil {
			return err
		}
		if !admin {
			return ErrNotReviewer
		}
		var found bool
		if err := tx.QueryRow(ctx, `SELECT app.identity_set_legal_hold($1, $2, NULLIF($3, ''))`, sessionID, hold, reason).Scan(&found); err != nil {
			return fmt.Errorf("legal hold: %w", err)
		}
		if !found {
			return ErrNotFound
		}
		return nil
	})
}

// PurgeAudit deletes audit events older than keep (at least one year),
// except for sessions under a legal hold.
func (store *PostgresStore) PurgeAudit(ctx context.Context, keep time.Duration) (int, error) {
	var removed int
	err := store.DB.QueryRow(ctx, `SELECT app.identity_purge_audit($1)`, keep).Scan(&removed)
	return removed, err
}

// RememberNonce records a signed request's nonce; false means it was seen
// before (a replay), possibly by another replica.
func (store *PostgresStore) RememberNonce(ctx context.Context, nonce string) (bool, error) {
	var fresh bool
	err := store.DB.QueryRow(ctx, `SELECT app.identity_remember_nonce($1)`, nonce).Scan(&fresh)
	return fresh, err
}

// ForgetOldNonces removes nonces older than the signature window.
func (store *PostgresStore) ForgetOldNonces(ctx context.Context) (int, error) {
	var removed int
	err := store.DB.QueryRow(ctx, `SELECT app.identity_forget_old_nonces()`).Scan(&removed)
	return removed, err
}

// IsRefused reports whether err is the database refusing an action under
// row-level security or a uniqueness rule (two open sessions).
func IsRefused(err error) bool {
	var pgErr *pgconn.PgError
	return errors.As(err, &pgErr) && (pgErr.Code == insufficientPrivilege || pgErr.Code == uniqueViolation)
}
