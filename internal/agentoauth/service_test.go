package agentoauth

import (
	"context"
	"crypto/sha256"
	"encoding/base64"
	"sync"
	"testing"
	"time"

	"github.com/google/uuid"
)

type memStore struct {
	mu      sync.Mutex
	clients map[string]Client
	codes   map[string]*CodeRecord
	used    map[string]bool
	tokens  map[string]TokenRecord
	revoked map[string]bool
}

func newMem() *memStore {
	return &memStore{clients: map[string]Client{}, codes: map[string]*CodeRecord{}, used: map[string]bool{}, tokens: map[string]TokenRecord{}, revoked: map[string]bool{}}
}
func (m *memStore) CreateClient(_ context.Context, c Client) error { m.clients[c.ID] = c; return nil }
func (m *memStore) Client(_ context.Context, id string) (Client, error) {
	c, ok := m.clients[id]
	if !ok {
		return Client{}, ErrNotFound
	}
	return c, nil
}
func (m *memStore) SaveCode(_ context.Context, c CodeRecord) error { m.codes[c.Hash] = &c; return nil }
func (m *memStore) ConsumeCode(_ context.Context, h string, now time.Time) (CodeRecord, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	c, ok := m.codes[h]
	if !ok || m.used[h] || now.After(c.ExpiresAt) {
		return CodeRecord{}, ErrNotFound
	}
	m.used[h] = true
	return *c, nil
}
func (m *memStore) RevokeFamilyOf(_ context.Context, h string, _ time.Time) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	t, ok := m.tokens[h]
	if !ok {
		return nil
	}
	for key, other := range m.tokens {
		if other.FamilyID == t.FamilyID {
			m.revoked[key] = true
		}
	}
	return nil
}
func (m *memStore) Touch(context.Context, string, time.Time) error { return nil }
func (m *memStore) Connections(_ context.Context, a uuid.UUID, now time.Time) ([]Connection, error) {
	seen := map[string]bool{}
	var out []Connection
	for h, t := range m.tokens {
		if t.AccountID == a && t.Kind == "refresh" && !m.revoked[h] && now.Before(t.ExpiresAt) && !seen[t.ClientID] {
			seen[t.ClientID] = true
			out = append(out, Connection{ClientID: t.ClientID, Name: m.clients[t.ClientID].Name, ExpiresAt: t.ExpiresAt})
		}
	}
	return out, nil
}
func (m *memStore) RevokeClient(_ context.Context, a uuid.UUID, client string, _ time.Time) error {
	for h, t := range m.tokens {
		if t.AccountID == a && t.ClientID == client {
			m.revoked[h] = true
		}
	}
	return nil
}
func (m *memStore) DeleteAccount(_ context.Context, a uuid.UUID) error {
	for h, t := range m.tokens {
		if t.AccountID == a {
			delete(m.tokens, h)
		}
	}
	return nil
}
func (m *memStore) SaveToken(_ context.Context, t TokenRecord) error {
	m.tokens[t.Hash] = t
	return nil
}
func (m *memStore) Token(_ context.Context, h string, now time.Time) (TokenRecord, error) {
	t, ok := m.tokens[h]
	if !ok || m.revoked[h] || now.After(t.ExpiresAt) {
		return TokenRecord{}, ErrNotFound
	}
	return t, nil
}
func (m *memStore) ConsumeRefresh(_ context.Context, h string, now time.Time) (TokenRecord, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	t, ok := m.tokens[h]
	if !ok || t.Kind != "refresh" || m.revoked[h] || now.After(t.ExpiresAt) {
		return TokenRecord{}, ErrNotFound
	}
	m.revoked[h] = true
	return t, nil
}

const verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"

func challenge() string {
	sum := sha256.Sum256([]byte(verifier))
	return base64.RawURLEncoding.EncodeToString(sum[:])
}

func setup(t *testing.T) (*Service, Client, AuthorizeRequest) {
	t.Helper()
	s := NewService(newMem())
	client, err := s.RegisterClient(context.Background(), "ChatGPT", []string{"https://chatgpt.com/cb"})
	if err != nil {
		t.Fatal(err)
	}
	return s, client, AuthorizeRequest{ClientID: client.ID, RedirectURI: "https://chatgpt.com/cb",
		CodeChallenge: challenge(), CodeChallengeMethod: "S256", ResponseType: "code"}
}

func TestFullFlowAndSingleUseCode(t *testing.T) {
	ctx := context.Background()
	s, client, req := setup(t)
	account := uuid.New()
	code, err := s.Approve(ctx, account, req)
	if err != nil {
		t.Fatal(err)
	}
	tokens, err := s.ExchangeCode(ctx, client.ID, code, req.RedirectURI, verifier)
	if err != nil {
		t.Fatal(err)
	}
	if got, err := s.AccountForToken(ctx, tokens.AccessToken); err != nil || got != account {
		t.Fatalf("token resolves to %v, %v", got, err)
	}
	if _, err := s.ExchangeCode(ctx, client.ID, code, req.RedirectURI, verifier); err == nil {
		t.Fatal("code worked twice")
	}
	// refresh rotates: the old refresh token dies, the new access token works.
	next, err := s.Refresh(ctx, client.ID, tokens.RefreshToken)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := s.Refresh(ctx, client.ID, tokens.RefreshToken); err == nil {
		t.Fatal("refresh token reused")
	}
	// The replay above ended the whole connection, new tokens included.
	if _, err := s.AccountForToken(ctx, next.AccessToken); err == nil {
		t.Fatal("access token survived a refresh-token replay")
	}
	if _, err := s.AccountForToken(ctx, next.RefreshToken); err == nil {
		t.Fatal("refresh token accepted as access token")
	}
}

func TestPKCEAndRedirectAreEnforced(t *testing.T) {
	ctx := context.Background()
	s, client, req := setup(t)
	code, _ := s.Approve(ctx, uuid.New(), req)
	if _, err := s.ExchangeCode(ctx, client.ID, code, req.RedirectURI, "wrong-verifier-wrong-verifier-wrong-verifier-123"); err == nil {
		t.Fatal("wrong verifier accepted")
	}
	bad := req
	bad.RedirectURI = "https://evil.example/cb"
	if _, err := s.Validate(ctx, bad); err == nil {
		t.Fatal("unregistered redirect accepted")
	}
	bad = req
	bad.CodeChallengeMethod = "plain"
	if _, err := s.Validate(ctx, bad); err == nil {
		t.Fatal("plain PKCE accepted")
	}
	if _, err := s.RegisterClient(ctx, "x", []string{"http://evil.example/cb"}); err == nil {
		t.Fatal("http redirect registered")
	}
}

func TestAgentAllowlist(t *testing.T) {
	id := "/api/v1/listings/123e4567-e89b-12d3-a456-426614174000"
	for _, c := range []struct {
		method, path string
		want         bool
	}{
		{"GET", "/api/v1/listings/search", true}, {"GET", id, true}, {"GET", id + "/quote", true},
		{"POST", "/api/v1/bookings", true}, {"GET", "/api/v1/bookings", true}, {"GET", "/api/v1/bookings/abc", true},
		{"POST", "/api/v1/bookings/abc/cancel", false}, {"POST", "/api/v1/bookings/abc/cancellation", false},
		{"GET", id + "/calendar-sync", false}, {"POST", "/api/v1/listings", false}, {"DELETE", id, false},
		{"POST", "/api/v1/oauth/consent", false}, {"GET", "/api/v1/messages", false},
	} {
		if got := AllowedForAgent(c.method, c.path); got != c.want {
			t.Errorf("%s %s = %v, want %v", c.method, c.path, got, c.want)
		}
	}
}

func TestReplayedRefreshTokenEndsTheWholeConnection(t *testing.T) {
	ctx := context.Background()
	s, client, req := setup(t)
	account := uuid.New()
	code, _ := s.Approve(ctx, account, req)
	first, _ := s.ExchangeCode(ctx, client.ID, code, req.RedirectURI, verifier)
	second, err := s.Refresh(ctx, client.ID, first.RefreshToken)
	if err != nil {
		t.Fatal(err)
	}
	// An attacker (or a confused client) replays the old refresh token.
	if _, err := s.Refresh(ctx, client.ID, first.RefreshToken); err == nil {
		t.Fatal("replay accepted")
	}
	if _, err := s.AccountForToken(ctx, second.AccessToken); err == nil {
		t.Fatal("access token still works after replay")
	}
	if _, err := s.Refresh(ctx, client.ID, second.RefreshToken); err == nil {
		t.Fatal("new refresh token still works after replay")
	}
}

func TestConnectionsListAndDisconnect(t *testing.T) {
	ctx := context.Background()
	s, client, req := setup(t)
	account := uuid.New()
	code, _ := s.Approve(ctx, account, req)
	tokens, _ := s.ExchangeCode(ctx, client.ID, code, req.RedirectURI, verifier)
	list, _ := s.Connections(ctx, account)
	if len(list) != 1 || list[0].Name != "ChatGPT" {
		t.Fatalf("connections: %+v", list)
	}
	if other, _ := s.Connections(ctx, uuid.New()); len(other) != 0 {
		t.Fatal("another guest sees this connection")
	}
	if err := s.Disconnect(ctx, account, client.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := s.AccountForToken(ctx, tokens.AccessToken); err == nil {
		t.Fatal("access token works after disconnect")
	}
	if list, _ := s.Connections(ctx, account); len(list) != 0 {
		t.Fatalf("still listed: %+v", list)
	}
}
