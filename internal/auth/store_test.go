package auth

import (
	"context"
	"crypto/rand"
	"crypto/rsa"
	"errors"
	"testing"
	"time"

	clerk "github.com/clerk/clerk-sdk-go/v2"
	"github.com/clerk/clerk-sdk-go/v2/jwt"
	"github.com/go-jose/go-jose/v4"
	josejwt "github.com/go-jose/go-jose/v4/jwt"
)

func signedToken(t *testing.T, custom map[string]any) (string, *clerk.JSONWebKey) {
	t.Helper()
	key, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatal(err)
	}
	signer, err := jose.NewSigner(jose.SigningKey{Algorithm: jose.RS256, Key: key}, (&jose.SignerOptions{}).WithHeader("kid", "test-key"))
	if err != nil {
		t.Fatal(err)
	}
	claims := map[string]any{
		"sub": "user_live",
		"iss": "https://clerk.example.com",
		"exp": time.Now().Add(time.Minute).Unix(),
	}
	for name, value := range custom {
		claims[name] = value
	}
	token, err := josejwt.Signed(signer).Claims(claims).Serialize()
	if err != nil {
		t.Fatal(err)
	}
	return token, &clerk.JSONWebKey{Key: &key.PublicKey, KeyID: "test-key", Algorithm: "RS256"}
}

func jwtParams(token string, key *clerk.JSONWebKey) *jwt.VerifyParams {
	return &jwt.VerifyParams{Token: token, JWK: key}
}

func TestOnlyADifferentSignedUserIDClaimCountsAsTheFirstClerkID(t *testing.T) {
	cases := map[string]struct {
		custom map[string]any
		want   ClerkIdentity
	}{
		"no claim configured": {nil, ClerkIdentity{UserID: "user_live"}},
		"new user":            {map[string]any{"userId": "user_live"}, ClerkIdentity{UserID: "user_live"}},
		"blank claim":         {map[string]any{"userId": ""}, ClerkIdentity{UserID: "user_live"}},
		"moved user":          {map[string]any{"userId": "user_sandbox"}, ClerkIdentity{UserID: "user_live", OriginalUserID: "user_sandbox"}},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			token, key := signedToken(t, test.custom)
			got, err := verifyWith(context.Background(), jwtParams(token, key))
			if err != nil {
				t.Fatal(err)
			}
			if got != test.want {
				t.Fatalf("identity = %+v, want %+v", got, test.want)
			}
		})
	}
}

func TestConfigFromLookupRequiresClerkSecretKey(t *testing.T) {
	tests := []struct {
		name    string
		values  map[string]string
		wantErr bool
	}{
		{
			name:   "valid secret key",
			values: map[string]string{"CLERK_SECRET_KEY": "sk_test_abc123"},
		},
		{
			name:   "secret key with surrounding whitespace",
			values: map[string]string{"CLERK_SECRET_KEY": "  sk_test_abc123  "},
		},
		{
			name:    "missing secret key",
			values:  map[string]string{},
			wantErr: true,
		},
		{
			name:    "blank secret key",
			values:  map[string]string{"CLERK_SECRET_KEY": "   "},
			wantErr: true,
		},
	}

	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			cfg, err := configFromLookup(func(key string) string {
				return test.values[key]
			})
			if test.wantErr {
				if err == nil {
					t.Fatal("expected an error")
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			if cfg.SecretKey != "sk_test_abc123" {
				t.Fatalf("unexpected secret key: %q", cfg.SecretKey)
			}
		})
	}
}

func TestNewClerkTokenVerifierRequiresSecretKey(t *testing.T) {
	if _, err := NewClerkTokenVerifier(ClerkConfig{}); err == nil {
		t.Fatal("expected an error for an empty secret key")
	}
}

type stubKeys struct {
	set   []*clerk.JSONWebKey
	err   error
	calls int
}

func (stub *stubKeys) fetch(context.Context) (*clerk.JSONWebKeySet, error) {
	stub.calls++
	if stub.err != nil {
		return nil, stub.err
	}
	return &clerk.JSONWebKeySet{Keys: stub.set}, nil
}

func cacheAt(stub *stubKeys, now *time.Time) *keyCache {
	cache := newKeyCache(stub.fetch)
	cache.now = func() time.Time { return *now }
	return cache
}

func TestSigningKeysAreFetchedOnceForManyRequests(t *testing.T) {
	token, key := signedToken(t, nil)
	stub := &stubKeys{set: []*clerk.JSONWebKey{key}}
	verifier := &ClerkTokenVerifier{keys: newKeyCache(stub.fetch)}
	for range 3 {
		if _, err := verifier.VerifyIDToken(context.Background(), token); err != nil {
			t.Fatal(err)
		}
	}
	if stub.calls != 1 {
		t.Fatalf("fetched %d times, want 1", stub.calls)
	}
}

func TestUnknownKeyIDsCannotForceAFetchPerRequest(t *testing.T) {
	now := time.Now()
	stub := &stubKeys{set: []*clerk.JSONWebKey{{KeyID: "current"}}}
	cache := cacheAt(stub, &now)
	for range 20 {
		if _, err := cache.key(context.Background(), "made-up"); err == nil {
			t.Fatal("an unknown key must be refused")
		}
	}
	if stub.calls != 1 {
		t.Fatalf("fetched %d times, want 1", stub.calls)
	}
}

func TestARotatedKeyIsFoundAfterTheRetryInterval(t *testing.T) {
	now := time.Now()
	stub := &stubKeys{set: []*clerk.JSONWebKey{{KeyID: "old"}}}
	cache := cacheAt(stub, &now)
	if _, err := cache.key(context.Background(), "old"); err != nil {
		t.Fatal(err)
	}
	stub.set = []*clerk.JSONWebKey{{KeyID: "new"}}
	now = now.Add(keyRetryInterval)
	if _, err := cache.key(context.Background(), "new"); err != nil {
		t.Fatal(err)
	}
}

func TestAClerkOutageKeepsKnownKeysWorkingForOneDay(t *testing.T) {
	now := time.Now()
	stub := &stubKeys{set: []*clerk.JSONWebKey{{KeyID: "current"}}}
	cache := cacheAt(stub, &now)
	if _, err := cache.key(context.Background(), "current"); err != nil {
		t.Fatal(err)
	}
	stub.err = errors.New("clerk down")
	now = now.Add(keyFreshFor)
	if _, err := cache.key(context.Background(), "current"); err != nil {
		t.Fatalf("a known key must survive an outage: %v", err)
	}
	now = now.Add(keyStaleLimit)
	if _, err := cache.key(context.Background(), "current"); !errors.Is(err, stub.err) {
		t.Fatalf("an old key must stop working, got %v", err)
	}
}

func TestARemovedKeyStopsWorkingOnceTheCacheRefreshes(t *testing.T) {
	now := time.Now()
	stub := &stubKeys{set: []*clerk.JSONWebKey{{KeyID: "revoked"}}}
	cache := cacheAt(stub, &now)
	if _, err := cache.key(context.Background(), "revoked"); err != nil {
		t.Fatal(err)
	}
	stub.set = nil
	now = now.Add(keyFreshFor)
	if _, err := cache.key(context.Background(), "revoked"); err == nil {
		t.Fatal("a removed key must be refused")
	}
}
