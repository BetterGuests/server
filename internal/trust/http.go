package trust

import (
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"strings"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

// HTTPHandler exposes /api/v1/trust/* and the host and admin switches. Every
// route needs a signed-in account; the account always comes from the
// session, never from the request body.
type HTTPHandler struct{ service *Service }

func NewHTTPHandler(service *Service) *HTTPHandler { return &HTTPHandler{service: service} }

const (
	maxBody    = 4 << 10
	dateLayout = "2006-01-02"
)

func signedIn(w http.ResponseWriter, r *http.Request) (uuid.UUID, bool) {
	account, ok := accounts.UserID(r.Context())
	if !ok {
		writeError(w, http.StatusUnauthorized, "sign in first")
		return uuid.Nil, false
	}
	return account, true
}

func decode(w http.ResponseWriter, r *http.Request, target any) bool {
	body, err := io.ReadAll(http.MaxBytesReader(w, r.Body, maxBody))
	if err != nil {
		writeError(w, http.StatusRequestEntityTooLarge, "request too large")
		return false
	}
	decoder := json.NewDecoder(strings.NewReader(string(body)))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(target); err != nil {
		writeError(w, http.StatusBadRequest, "invalid JSON request")
		return false
	}
	return true
}

// Status: GET /api/v1/trust/status
func (handler *HTTPHandler) Status(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	status, err := handler.service.Status(r.Context(), account)
	respond(w, status, err)
}

// SyncPhone: POST /api/v1/trust/phone. No body: the number is read from
// Clerk after the guest verifies it there.
func (handler *HTTPHandler) SyncPhone(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	status, err := handler.service.SyncPhone(r.Context(), account)
	respond(w, status, err)
}

// AcceptAgreement: POST /api/v1/trust/agreement {"version": "..."}
func (handler *HTTPHandler) AcceptAgreement(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	var input struct {
		Version string `json:"version"`
	}
	if !decode(w, r, &input) {
		return
	}
	status, err := handler.service.AcceptAgreement(r.Context(), account, input.Version)
	respond(w, status, err)
}

// Requirements: GET /api/v1/trust/requirements?listing_id=&starts_on=&ends_on=
func (handler *HTTPHandler) Requirements(w http.ResponseWriter, r *http.Request) {
	account, ok := signedIn(w, r)
	if !ok {
		return
	}
	query := r.URL.Query()
	listingID, err := uuid.Parse(query.Get("listing_id"))
	if err != nil {
		writeError(w, http.StatusBadRequest, "listing_id is required")
		return
	}
	startsOn, errStart := time.Parse(dateLayout, query.Get("starts_on"))
	endsOn, errEnd := time.Parse(dateLayout, query.Get("ends_on"))
	if errStart != nil || errEnd != nil {
		writeError(w, http.StatusBadRequest, ErrBadDates.Error())
		return
	}
	decision, err := handler.service.Requirements(r.Context(), account, listingID, startsOn, endsOn)
	respond(w, decision, err)
}

// ListingRequirement: GET and PUT /api/v1/listings/{listing_id}/guest-id-requirement
func (handler *HTTPHandler) ListingRequirement(w http.ResponseWriter, r *http.Request) {
	host, ok := signedIn(w, r)
	if !ok {
		return
	}
	listingID, err := uuid.Parse(r.PathValue("listing_id"))
	if err != nil {
		writeError(w, http.StatusNotFound, ErrNotListingHost.Error())
		return
	}
	if r.Method == http.MethodPut {
		var input struct {
			Required bool `json:"required"`
		}
		if !decode(w, r, &input) {
			return
		}
		if err := handler.service.SetListingRequirement(r.Context(), host, listingID, input.Required); err != nil {
			respond(w, nil, err)
			return
		}
	}
	required, err := handler.service.ListingRequirement(r.Context(), host, listingID)
	respond(w, map[string]bool{"required": required}, err)
}

// TeamRequirement: PUT /api/v1/admin/accounts/{account_id}/id-requirement
// {"required": true, "reason": "..."}
func (handler *HTTPHandler) TeamRequirement(w http.ResponseWriter, r *http.Request) {
	admin, ok := signedIn(w, r)
	if !ok {
		return
	}
	accountID, err := uuid.Parse(r.PathValue("account_id"))
	if err != nil {
		writeError(w, http.StatusNotFound, "account not found")
		return
	}
	var input struct {
		Required bool   `json:"required"`
		Reason   string `json:"reason"`
	}
	if !decode(w, r, &input) {
		return
	}
	err = handler.service.SetTeamRequirement(r.Context(), admin, accountID, input.Required, strings.TrimSpace(input.Reason))
	respond(w, map[string]bool{"required": input.Required}, err)
}

// LinkClearance: PUT /api/v1/admin/accounts/{account_id}/link-clearance
// {"cleared": true, "reason": "..."}: a person reviewed a refusal.
func (handler *HTTPHandler) LinkClearance(w http.ResponseWriter, r *http.Request) {
	admin, ok := signedIn(w, r)
	if !ok {
		return
	}
	accountID, err := uuid.Parse(r.PathValue("account_id"))
	if err != nil {
		writeError(w, http.StatusNotFound, "account not found")
		return
	}
	var input struct {
		Cleared bool   `json:"cleared"`
		Reason  string `json:"reason"`
	}
	if !decode(w, r, &input) {
		return
	}
	err = handler.service.SetLinkClearance(r.Context(), admin, accountID, input.Cleared, strings.TrimSpace(input.Reason))
	respond(w, map[string]bool{"cleared": input.Cleared}, err)
}

func respond(w http.ResponseWriter, value any, err error) {
	switch {
	case err == nil:
		writeJSON(w, http.StatusOK, value)
	case errors.Is(err, ErrNoVerifiedPhone):
		writeJSON(w, http.StatusConflict, map[string]string{"error": err.Error(), "code": "phone_not_verified"})
	case errors.Is(err, ErrAgreementOutdated), errors.Is(err, ErrReasonRequired), errors.Is(err, ErrBadDates):
		writeError(w, http.StatusUnprocessableEntity, err.Error())
	case errors.Is(err, ErrNotListingHost), errors.Is(err, ErrListingNotFound):
		writeError(w, http.StatusNotFound, err.Error())
	case errors.Is(err, ErrNotAdmin):
		writeError(w, http.StatusForbidden, err.Error())
	default:
		slog.Error("Trust request failed", "error", err)
		writeError(w, http.StatusInternalServerError, "something went wrong; nothing was changed")
	}
}

func writeJSON(w http.ResponseWriter, status int, value any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(value)
}

func writeError(w http.ResponseWriter, status int, message string) {
	writeJSON(w, status, map[string]string{"error": message})
}
