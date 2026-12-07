// Package agentoauth is a small OAuth 2.1 authorization server for AI agents.
// Guests sign in with their normal BetterGuests account on the web consent page;
// the agent receives its own limited token (prefix bgat_) that only works on the
// endpoints in AllowedForAgent, never the whole API.
package agentoauth

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"log/slog"
	"net/url"
	"strings"
	"time"

	"github.com/google/uuid"
)

const (
	AccessPrefix  = "bgat_"
	refreshPrefix = "bgrt_"
	accessTTL     = time.Hour
	refreshTTL    = 30 * 24 * time.Hour
	codeTTL       = 5 * time.Minute
)

var (
	ErrInvalidClient  = errors.New("unknown client")
	ErrInvalidRequest = errors.New("invalid request")
	ErrInvalidGrant   = errors.New("invalid or expired grant")
	ErrInvalidToken   = errors.New("invalid token")
	ErrNotFound       = errors.New("not found")
)

type Client struct {
	ID           string
	Name         string
	RedirectURIs []string
}

type CodeRecord struct {
	Hash          string
	ClientID      string
	AccountID     uuid.UUID
	RedirectURI   string
	CodeChallenge string
	FamilyID      uuid.UUID
	ExpiresAt     time.Time
}

type TokenRecord struct {
	Hash      string
	Kind      string // "access" or "refresh"
	ClientID  string
	AccountID uuid.UUID
	FamilyID  uuid.UUID
	ExpiresAt time.Time
}

// Connection is one app a guest has connected, as shown on their account page.
type Connection struct {
	ClientID   string
	Name       string
	LastUsedAt *time.Time
	ExpiresAt  time.Time
}

// Store persists clients, one-time codes and tokens. ConsumeCode and
// ConsumeRefresh must be atomic: they return the record only for the first caller.
type Store interface {
	CreateClient(ctx context.Context, client Client) error
	Client(ctx context.Context, id string) (Client, error)
	SaveCode(ctx context.Context, code CodeRecord) error
	ConsumeCode(ctx context.Context, hash string, now time.Time) (CodeRecord, error)
	SaveToken(ctx context.Context, token TokenRecord) error
	Token(ctx context.Context, hash string, now time.Time) (TokenRecord, error)
	ConsumeRefresh(ctx context.Context, hash string, now time.Time) (TokenRecord, error)
	// RevokeFamilyOf ends every token issued from the same sign-in as hash.
	RevokeFamilyOf(ctx context.Context, hash string, now time.Time) error
	// Touch records use of an access token; it may skip writes that are too recent.
	Touch(ctx context.Context, hash string, now time.Time) error
	Connections(ctx context.Context, accountID uuid.UUID, now time.Time) ([]Connection, error)
	RevokeClient(ctx context.Context, accountID uuid.UUID, clientID string, now time.Time) error
	DeleteAccount(ctx context.Context, accountID uuid.UUID) error
}

type Service struct {
	store Store
	now   func() time.Time
}

func NewService(store Store) *Service { return &Service{store: store, now: time.Now} }

type AuthorizeRequest struct {
	ClientID            string
	RedirectURI         string
	CodeChallenge       string
	CodeChallengeMethod string
	ResponseType        string
}

type Tokens struct {
	AccessToken  string
	RefreshToken string
	ExpiresIn    int
}

func (s *Service) RegisterClient(ctx context.Context, name string, redirectURIs []string) (Client, error) {
	name = strings.TrimSpace(name)
	if name == "" || len(name) > 100 || len(redirectURIs) == 0 || len(redirectURIs) > 5 {
		return Client{}, ErrInvalidRequest
	}
	for _, uri := range redirectURIs {
		if !validRedirectURI(uri) {
			return Client{}, ErrInvalidRequest
		}
	}
	client := Client{ID: "bgc_" + randomString(16), Name: name, RedirectURIs: redirectURIs}
	if err := s.store.CreateClient(ctx, client); err != nil {
		return Client{}, err
	}
	return client, nil
}

func validRedirectURI(raw string) bool {
	u, err := url.Parse(raw)
	if err != nil || u.Fragment != "" || u.User != nil || u.Host == "" {
		return false
	}
	switch u.Scheme {
	case "https":
		return true
	case "http":
		return u.Hostname() == "localhost" || u.Hostname() == "127.0.0.1"
	}
	return false
}

// Validate checks an authorization request against the registered client.
func (s *Service) Validate(ctx context.Context, req AuthorizeRequest) (Client, error) {
	client, err := s.store.Client(ctx, req.ClientID)
	if err != nil {
		return Client{}, ErrInvalidClient
	}
	registered := false
	for _, uri := range client.RedirectURIs {
		if uri == req.RedirectURI {
			registered = true
		}
	}
	if !registered {
		return Client{}, ErrInvalidRequest
	}
	if req.ResponseType != "code" || req.CodeChallengeMethod != "S256" || len(req.CodeChallenge) < 43 || len(req.CodeChallenge) > 128 {
		return Client{}, ErrInvalidRequest
	}
	return client, nil
}

// Approve is called after the signed-in guest agrees; it returns the one-time code.
func (s *Service) Approve(ctx context.Context, accountID uuid.UUID, req AuthorizeRequest) (string, error) {
	if _, err := s.Validate(ctx, req); err != nil {
		return "", err
	}
	code := randomString(32)
	err := s.store.SaveCode(ctx, CodeRecord{
		Hash: hash(code), ClientID: req.ClientID, AccountID: accountID, RedirectURI: req.RedirectURI,
		CodeChallenge: req.CodeChallenge, FamilyID: uuid.New(), ExpiresAt: s.now().Add(codeTTL),
	})
	return code, err
}

func (s *Service) ExchangeCode(ctx context.Context, clientID, code, redirectURI, verifier string) (Tokens, error) {
	record, err := s.store.ConsumeCode(ctx, hash(code), s.now())
	if err != nil {
		return Tokens{}, ErrInvalidGrant
	}
	sum := sha256.Sum256([]byte(verifier))
	challenge := base64.RawURLEncoding.EncodeToString(sum[:])
	if record.ClientID != clientID || record.RedirectURI != redirectURI ||
		len(verifier) < 43 || len(verifier) > 128 ||
		subtle.ConstantTimeCompare([]byte(challenge), []byte(record.CodeChallenge)) != 1 {
		return Tokens{}, ErrInvalidGrant
	}
	return s.issue(ctx, clientID, record.AccountID, record.FamilyID)
}

func (s *Service) Refresh(ctx context.Context, clientID, refreshToken string) (Tokens, error) {
	if !strings.HasPrefix(refreshToken, refreshPrefix) {
		return Tokens{}, ErrInvalidGrant
	}
	record, err := s.store.ConsumeRefresh(ctx, hash(refreshToken), s.now())
	if err != nil {
		// A refresh token that was already used (or is unknown) is a replay: end the
		// whole connection so a stolen copy cannot keep working.
		_ = s.store.RevokeFamilyOf(ctx, hash(refreshToken), s.now())
		return Tokens{}, ErrInvalidGrant
	}
	if record.ClientID != clientID {
		return Tokens{}, ErrInvalidGrant
	}
	return s.issue(ctx, clientID, record.AccountID, record.FamilyID)
}

func (s *Service) issue(ctx context.Context, clientID string, accountID, familyID uuid.UUID) (Tokens, error) {
	access, refresh := AccessPrefix+randomString(32), refreshPrefix+randomString(32)
	now := s.now()
	for _, t := range []TokenRecord{
		{Hash: hash(access), Kind: "access", ClientID: clientID, AccountID: accountID, FamilyID: familyID, ExpiresAt: now.Add(accessTTL)},
		{Hash: hash(refresh), Kind: "refresh", ClientID: clientID, AccountID: accountID, FamilyID: familyID, ExpiresAt: now.Add(refreshTTL)},
	} {
		if err := s.store.SaveToken(ctx, t); err != nil {
			return Tokens{}, err
		}
	}
	return Tokens{AccessToken: access, RefreshToken: refresh, ExpiresIn: int(accessTTL.Seconds())}, nil
}

// AccountForToken resolves a bgat_ access token to the guest who approved it.
func (s *Service) AccountForToken(ctx context.Context, token string) (uuid.UUID, error) {
	if !strings.HasPrefix(token, AccessPrefix) {
		return uuid.Nil, ErrInvalidToken
	}
	record, err := s.store.Token(ctx, hash(token), s.now())
	if err != nil || record.Kind != "access" {
		return uuid.Nil, ErrInvalidToken
	}
	if err := s.store.Touch(ctx, hash(token), s.now()); err != nil {
		slog.Warn("record agent token use", "error", err)
	}
	return record.AccountID, nil
}

// Connections lists the apps a guest has connected and not disconnected.
func (s *Service) Connections(ctx context.Context, accountID uuid.UUID) ([]Connection, error) {
	return s.store.Connections(ctx, accountID, s.now())
}

// Disconnect revokes every token an app holds for this guest, effective at once.
func (s *Service) Disconnect(ctx context.Context, accountID uuid.UUID, clientID string) error {
	return s.store.RevokeClient(ctx, accountID, clientID, s.now())
}

// ForgetAccount removes everything an account's connections hold (account deletion).
func (s *Service) ForgetAccount(ctx context.Context, accountID uuid.UUID) error {
	return s.store.DeleteAccount(ctx, accountID)
}

// AllowedForAgent is the only part of the API an agent token may reach.
func AllowedForAgent(method, path string) bool {
	switch {
	case method == "GET" && (path == "/api/v1/listings/search" || path == "/api/v1/bookings"):
		return true
	case method == "POST" && path == "/api/v1/bookings":
		return true
	case method == "GET" && strings.HasPrefix(path, "/api/v1/listings/"):
		rest := strings.TrimPrefix(path, "/api/v1/listings/")
		id, tail, _ := strings.Cut(rest, "/")
		return id != "" && (tail == "" || tail == "quote")
	case method == "GET" && strings.HasPrefix(path, "/api/v1/bookings/"):
		id := strings.TrimPrefix(path, "/api/v1/bookings/")
		return id != "" && !strings.Contains(id, "/")
	}
	return false
}

func hash(secret string) string {
	sum := sha256.Sum256([]byte(secret))
	return hex.EncodeToString(sum[:])
}

func randomString(n int) string {
	b := make([]byte, n)
	if _, err := rand.Read(b); err != nil {
		panic(err)
	}
	return base64.RawURLEncoding.EncodeToString(b)
}
