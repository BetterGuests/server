package pms

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

const maxRequestBytes = 32 << 10

type HTTPHandler struct {
	importer Importer
	signIns  SignIns
	linked   ConnectionChecker
}

func (handler *HTTPHandler) WithSignIns(signIns SignIns) *HTTPHandler {
	handler.signIns = signIns
	return handler
}

type ConnectionChecker interface {
	Connected(ctx context.Context, hostID uuid.UUID) (bool, error)
}

func (handler *HTTPHandler) WithConnectionCheck(checker ConnectionChecker) *HTTPHandler {
	handler.linked = checker
	return handler
}

type authorizeRequest struct {
	Provider ProviderName `json:"provider"`
}

type signInRequest struct {
	Provider ProviderName `json:"provider"`
	Code     string       `json:"code"`
	State    string       `json:"state"`
}

func (handler *HTTPHandler) Providers(w http.ResponseWriter, r *http.Request) {
	ready := []ProviderName{}
	if handler.signIns != nil {
		ready = handler.signIns.Providers()
	}
	connected := false
	if hostID, ok := accounts.UserID(r.Context()); ok && handler.linked != nil {
		found, err := handler.linked.Connected(r.Context(), hostID)
		if err != nil {
			slog.Error("Check property system connection", "error", err)
		}
		connected = found
	}
	respond(w, map[string]any{"sign_in": ready, "connected": connected}, nil)
}

func (handler *HTTPHandler) Authorize(w http.ResponseWriter, r *http.Request) {
	var request authorizeRequest
	hostID, ok := accept(w, r, &request)
	if !ok {
		return
	}
	if handler.signIns == nil {
		respond(w, nil, ErrUnknownProvider)
		return
	}
	address, err := handler.signIns.Start(hostID, request.Provider)
	respond(w, map[string]string{"url": address}, err)
}

func (handler *HTTPHandler) Connect(w http.ResponseWriter, r *http.Request) {
	var request signInRequest
	hostID, ok := accept(w, r, &request)
	if !ok {
		return
	}
	if handler.signIns == nil {
		respond(w, nil, ErrUnknownProvider)
		return
	}
	pass, err := handler.signIns.Finish(r.Context(), hostID, request.Provider, request.Code, request.State)
	respond(w, map[string]string{"pass": pass}, err)
}

func NewHTTPHandler(importer Importer) *HTTPHandler {
	return &HTTPHandler{importer: importer}
}

type connectionRequest struct {
	Provider ProviderName `json:"provider"`
	Account  string       `json:"account"`
	Secret   string       `json:"secret"`
}

type importRequest struct {
	connectionRequest
	PropertyIDs []string          `json:"property_ids"`
	Answers     map[string]Answer `json:"answers"`
}

func (handler *HTTPHandler) Preview(w http.ResponseWriter, r *http.Request) {
	var request connectionRequest
	hostID, ok := accept(w, r, &request)
	if !ok {
		return
	}
	candidates, err := handler.importer.Preview(r.Context(), hostID, request.Provider, Credentials{Account: request.Account, Secret: request.Secret})
	respond(w, map[string]any{"properties": candidates}, err)
}

func (handler *HTTPHandler) Import(w http.ResponseWriter, r *http.Request) {
	var request importRequest
	hostID, ok := accept(w, r, &request)
	if !ok {
		return
	}
	outcomes, err := handler.importer.Import(r.Context(), hostID, request.Provider, Credentials{Account: request.Account, Secret: request.Secret}, Selection{PropertyIDs: request.PropertyIDs, Answers: request.Answers})
	respond(w, map[string]any{"results": outcomes}, err)
}

func accept(w http.ResponseWriter, r *http.Request, into any) (uuid.UUID, bool) {
	hostID, ok := accounts.UserID(r.Context())
	if !ok {
		write(w, http.StatusUnauthorized, map[string]string{"error": "authentication required"})
		return uuid.Nil, false
	}
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxRequestBytes))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(into); err != nil || decoder.Decode(&struct{}{}) != io.EOF {
		write(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON request"})
		return uuid.Nil, false
	}
	return hostID, true
}

func respond(w http.ResponseWriter, body any, err error) {
	if err == nil {
		write(w, http.StatusOK, body)
		return
	}
	status, known := statusFor(err)
	if status >= http.StatusInternalServerError {
		slog.Warn("property system import", "error", err)
	}
	message := "could not import your places"
	if known != nil {
		message = known.Error()
	}
	write(w, status, map[string]string{"error": message})
}

func statusFor(err error) (int, error) {
	statuses := []struct {
		known  error
		status int
	}{
		{ErrUnknownProvider, http.StatusBadRequest},
		{ErrCredentialsRequired, http.StatusBadRequest},
		{ErrNothingSelected, http.StatusBadRequest},
		{ErrTooManySelected, http.StatusBadRequest},
		{ErrSignInExpired, http.StatusUnprocessableEntity},
		{ErrCredentialsRefused, http.StatusUnprocessableEntity},
		{ErrProviderBusy, http.StatusServiceUnavailable},
		{ErrProviderFailed, http.StatusBadGateway},
	}
	for _, entry := range statuses {
		if errors.Is(err, entry.known) {
			return entry.status, entry.known
		}
	}
	return http.StatusInternalServerError, nil
}

func write(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}
