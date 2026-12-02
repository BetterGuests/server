package identity

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"

	"github.com/google/uuid"
)

// The identity-verification service's own HTTP API. It has no public domain:
// only the main API calls it, over Railway private networking, and every
// request must carry a valid signature (servicesig.go). The account a
// request acts for comes only from that signature, never from the body.

type accountKey struct{}

const maxJSONBytes = 16 << 10

type HTTPHandler struct {
	service  *Service
	verifier *Verifier
	ready    func(ctx context.Context) error
}

func NewHTTPHandler(service *Service, verifier *Verifier, ready func(ctx context.Context) error) *HTTPHandler {
	return &HTTPHandler{service: service, verifier: verifier, ready: ready}
}

func (handler *HTTPHandler) Routes() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /health", func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(http.StatusOK) })
	mux.HandleFunc("GET /ready", handler.readiness)
	signed := func(pattern string, next func(http.ResponseWriter, *http.Request, uuid.UUID, []byte)) {
		mux.Handle(pattern, handler.authenticate(next))
	}
	signed("POST /internal/v1/sessions", handler.start)
	signed("POST /internal/v1/sessions/claim", handler.claim)
	signed("GET /internal/v1/sessions/{session_id}", handler.status)
	signed("PUT /internal/v1/sessions/{session_id}/documents/{side}", handler.upload)
	signed("POST /internal/v1/sessions/{session_id}/submit", handler.submit)
	signed("POST /internal/v1/sessions/{session_id}/cancel", handler.cancel)
	signed("GET /internal/v1/status", handler.latest)
	signed("GET /internal/v1/requirements", handler.requirements)
	signed("GET /internal/v1/reviews", handler.queue)
	signed("GET /internal/v1/reviews/{session_id}", handler.reviewItem)
	signed("GET /internal/v1/reviews/{session_id}/documents/{document_id}", handler.reviewPhoto)
	signed("POST /internal/v1/reviews/{session_id}/decision", handler.decide)
	signed("POST /internal/v1/reviews/{session_id}/hold", handler.hold)
	return mux
}

func (handler *HTTPHandler) readiness(w http.ResponseWriter, r *http.Request) {
	if handler.ready != nil {
		if err := handler.ready(r.Context()); err != nil {
			w.WriteHeader(http.StatusServiceUnavailable)
			return
		}
	}
	w.WriteHeader(http.StatusOK)
}

func (handler *HTTPHandler) authenticate(next func(http.ResponseWriter, *http.Request, uuid.UUID, []byte)) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Cache-Control", "no-store")
		body, err := io.ReadAll(http.MaxBytesReader(w, r.Body, MaxUploadBytes+1))
		if err != nil || len(body) > MaxUploadBytes {
			writeError(w, http.StatusRequestEntityTooLarge, ErrUploadTooLarge.Error())
			return
		}
		account, err := handler.verifier.Verify(r, body)
		if err != nil {
			slog.Warn("Refused an unsigned identity request", "path", r.URL.Path)
			writeError(w, http.StatusUnauthorized, "unauthorized")
			return
		}
		next(w, r, account, body)
	})
}

func pathID(w http.ResponseWriter, r *http.Request, name string) (uuid.UUID, bool) {
	id, err := uuid.Parse(r.PathValue(name))
	if err != nil {
		writeError(w, http.StatusNotFound, ErrNotFound.Error())
		return uuid.Nil, false
	}
	return id, true
}

func decodeJSON(w http.ResponseWriter, body []byte, target any) bool {
	if len(body) > maxJSONBytes {
		writeError(w, http.StatusRequestEntityTooLarge, "request too large")
		return false
	}
	decoder := json.NewDecoder(bytes.NewReader(body))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(target); err != nil {
		writeError(w, http.StatusBadRequest, "invalid JSON request")
		return false
	}
	if decoder.More() {
		writeError(w, http.StatusBadRequest, "request body must contain one JSON object")
		return false
	}
	return true
}

func (handler *HTTPHandler) start(w http.ResponseWriter, r *http.Request, account uuid.UUID, body []byte) {
	var input struct {
		Consent       bool   `json:"consent"`
		PolicyVersion string `json:"policy_version"`
		State         string `json:"state"`
		CurrentState  string `json:"current_state"`
	}
	if !decodeJSON(w, body, &input) {
		return
	}
	started, err := handler.service.StartAt(r.Context(), account, input.Consent, input.PolicyVersion, input.State, input.CurrentState)
	respond(w, http.StatusCreated, started, err)
}

func (handler *HTTPHandler) claim(w http.ResponseWriter, r *http.Request, account uuid.UUID, body []byte) {
	var input struct {
		Token string `json:"token"`
	}
	if !decodeJSON(w, body, &input) {
		return
	}
	session, err := handler.service.Claim(r.Context(), account, input.Token)
	respond(w, http.StatusOK, session, err)
}

func (handler *HTTPHandler) status(w http.ResponseWriter, r *http.Request, account uuid.UUID, _ []byte) {
	sessionID, ok := pathID(w, r, "session_id")
	if !ok {
		return
	}
	session, err := handler.service.Status(r.Context(), account, sessionID)
	respond(w, http.StatusOK, session, err)
}

func (handler *HTTPHandler) latest(w http.ResponseWriter, r *http.Request, account uuid.UUID, _ []byte) {
	session, err := handler.service.Latest(r.Context(), account)
	if errors.Is(err, ErrNotFound) {
		writeJSON(w, http.StatusOK, map[string]string{"state": string(StateNotStarted)})
		return
	}
	respond(w, http.StatusOK, session, err)
}

func (handler *HTTPHandler) requirements(w http.ResponseWriter, r *http.Request, _ uuid.UUID, _ []byte) {
	writeJSON(w, http.StatusOK, handler.service.Requirements(r.URL.Query().Get("state")))
}

func (handler *HTTPHandler) upload(w http.ResponseWriter, r *http.Request, account uuid.UUID, body []byte) {
	sessionID, ok := pathID(w, r, "session_id")
	if !ok {
		return
	}
	kind := DocumentType(r.URL.Query().Get("document_type"))
	issuer, ok := issuerFromQuery(w, r, isLicense(kind))
	if !ok {
		return
	}
	session, quality, err := handler.service.Upload(r.Context(), account, sessionID, kind, Side(r.PathValue("side")), body, issuer)
	respond(w, http.StatusOK, struct {
		Session Session `json:"session"`
		Quality Quality `json:"quality"`
	}{session, quality}, err)
}

func (handler *HTTPHandler) submit(w http.ResponseWriter, r *http.Request, account uuid.UUID, _ []byte) {
	sessionID, ok := pathID(w, r, "session_id")
	if !ok {
		return
	}
	current, err := handler.service.Status(r.Context(), account, sessionID)
	if err != nil {
		respond(w, http.StatusOK, current, err)
		return
	}
	issuer, ok := issuerFromQuery(w, r, isLicense(current.DocumentType))
	if !ok {
		return
	}
	ctx := WithAccountName(r.Context(), AccountName{First: r.URL.Query().Get("account_first"), Last: r.URL.Query().Get("account_last")})
	session, err := handler.service.Submit(ctx, account, sessionID, issuer)
	respond(w, http.StatusOK, session, err)
}

func (handler *HTTPHandler) cancel(w http.ResponseWriter, r *http.Request, account uuid.UUID, _ []byte) {
	sessionID, ok := pathID(w, r, "session_id")
	if !ok {
		return
	}
	session, err := handler.service.Cancel(r.Context(), account, sessionID)
	respond(w, http.StatusOK, session, err)
}

func (handler *HTTPHandler) queue(w http.ResponseWriter, r *http.Request, account uuid.UUID, _ []byte) {
	queue, err := handler.service.ReviewQueue(r.Context(), account, maxQueue)
	respond(w, http.StatusOK, map[string][]Session{"reviews": queue}, err)
}

func (handler *HTTPHandler) reviewItem(w http.ResponseWriter, r *http.Request, account uuid.UUID, _ []byte) {
	sessionID, ok := pathID(w, r, "session_id")
	if !ok {
		return
	}
	item, err := handler.service.ReviewItem(r.Context(), account, sessionID)
	respond(w, http.StatusOK, item, err)
}

func (handler *HTTPHandler) reviewPhoto(w http.ResponseWriter, r *http.Request, account uuid.UUID, _ []byte) {
	sessionID, ok := pathID(w, r, "session_id")
	if !ok {
		return
	}
	documentID, ok := pathID(w, r, "document_id")
	if !ok {
		return
	}
	photo, err := handler.service.ReviewPhoto(r.Context(), account, sessionID, documentID)
	if err != nil {
		respond(w, http.StatusOK, nil, err)
		return
	}
	w.Header().Set("Content-Type", "image/jpeg")
	w.Header().Set("Content-Disposition", "inline")
	w.Header().Set("X-Content-Type-Options", "nosniff")
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write(photo)
}

func (handler *HTTPHandler) decide(w http.ResponseWriter, r *http.Request, account uuid.UUID, body []byte) {
	sessionID, ok := pathID(w, r, "session_id")
	if !ok {
		return
	}
	var input struct {
		Action string `json:"action"`
		Reason string `json:"reason"`
	}
	if !decodeJSON(w, body, &input) {
		return
	}
	action := map[string]Action{"approve": ActionApprove, "reject": ActionReject, "revoke": ActionRevoke}[input.Action]
	if action == "" {
		writeError(w, http.StatusBadRequest, "action must be approve, reject or revoke")
		return
	}
	session, err := handler.service.Decide(r.Context(), account, sessionID, action, DecisionReason(input.Reason))
	respond(w, http.StatusOK, session, err)
}

func (handler *HTTPHandler) hold(w http.ResponseWriter, r *http.Request, account uuid.UUID, body []byte) {
	sessionID, ok := pathID(w, r, "session_id")
	if !ok {
		return
	}
	var input struct {
		Hold   bool   `json:"hold"`
		Reason string `json:"reason"`
	}
	if !decodeJSON(w, body, &input) {
		return
	}
	err := handler.service.SetLegalHold(r.Context(), account, sessionID, input.Hold, input.Reason)
	respond(w, http.StatusOK, map[string]bool{"held": input.Hold}, err)
}

func respond(w http.ResponseWriter, status int, value any, err error) {
	if err == nil {
		writeJSON(w, status, value)
		return
	}
	switch {
	case errors.Is(err, ErrNotFound):
		writeError(w, http.StatusNotFound, ErrNotFound.Error())
	case errors.Is(err, ErrPassportOnly):
		writeError(w, http.StatusUnprocessableEntity, err.Error())
	case errors.Is(err, ErrNotReviewer), errors.Is(err, ErrOwnReview):
		writeError(w, http.StatusForbidden, err.Error())
	case errors.Is(err, ErrHandoffInvalid), errors.Is(err, ErrHandoffAccount):
		writeError(w, http.StatusGone, ErrHandoffInvalid.Error())
	case errors.Is(err, ErrConsentRequired), errors.Is(err, ErrPolicyOutdated),
		errors.Is(err, ErrFaceLocationRequired), errors.Is(err, ErrFaceAdultsOnly), errors.Is(err, ErrUnknownDocument),
		errors.Is(err, ErrWrongSide), errors.Is(err, ErrSidesMissing), errors.Is(err, ErrDecisionReason),
		errors.Is(err, ErrSideNotOffered), errors.Is(err, ErrBiometricConsent), errors.Is(err, ErrSelfieMissing),
		errors.Is(err, ErrUnsupportedImage), errors.Is(err, ErrImageDimensions), errors.Is(err, ErrImageCorrupt):
		writeError(w, http.StatusUnprocessableEntity, err.Error())
	case errors.Is(err, ErrUploadTooLarge):
		writeError(w, http.StatusRequestEntityTooLarge, err.Error())
	case errors.Is(err, ErrInvalidTransition), errors.Is(err, ErrDocumentChanged), errors.Is(err, ErrDocumentsUnloaded):
		writeError(w, http.StatusConflict, rootMessage(err))
	case IsRefused(err):
		writeError(w, http.StatusConflict, "that step isn't allowed now")
	default:
		slog.Error("Identity request failed", "error_kind", errorKind(err))
		writeError(w, http.StatusInternalServerError, "the ID check couldn't finish; nothing was approved")
	}
}

// rootMessage keeps user-facing text to the package's own sentences.
func rootMessage(err error) string {
	for _, known := range []error{ErrDocumentChanged, ErrDocumentsUnloaded} {
		if errors.Is(err, known) {
			return known.Error()
		}
	}
	return ErrInvalidTransition.Error()
}

func writeJSON(w http.ResponseWriter, status int, value any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(value)
}

func writeError(w http.ResponseWriter, status int, message string) {
	writeJSON(w, status, map[string]string{"error": message})
}

// issuerFromQuery reads ?issuing_region=XX&barcode=skip. The state is
// required for a license or state ID.
func issuerFromQuery(w http.ResponseWriter, r *http.Request, required bool) (Issuer, bool) {
	region := r.URL.Query().Get("issuing_region")
	if (region == "" && required) || (region != "" && !validIssuer(region)) {
		writeError(w, http.StatusUnprocessableEntity, ErrIssuerRequired.Error())
		return Issuer{}, false
	}
	return Issuer{Region: region, SkipBarcode: r.URL.Query().Get("barcode") == "skip"}, true
}
