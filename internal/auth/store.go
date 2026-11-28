package auth

import (
	"context"
	"errors"
	"fmt"
	"os"
	"strings"
	"sync"
	"time"

	clerk "github.com/clerk/clerk-sdk-go/v2"
	"github.com/clerk/clerk-sdk-go/v2/jwks"
	"github.com/clerk/clerk-sdk-go/v2/jwt"
)

type ClerkTokenVerifier struct {
	keys *keyCache
}

type keyCache struct {
	fetch       keyFetcher
	now         func() time.Time
	mutex       sync.Mutex
	known       map[string]*clerk.JSONWebKey
	fetchedAt   time.Time
	attemptedAt time.Time
	failure     error
}

func newKeyCache(fetch keyFetcher) *keyCache {
	return &keyCache{fetch: fetch, now: time.Now}
}

func (cache *keyCache) key(ctx context.Context, keyID string) (*clerk.JSONWebKey, error) {
	cache.mutex.Lock()
	defer cache.mutex.Unlock()
	now := cache.now()
	fresh := now.Sub(cache.fetchedAt) < keyFreshFor
	if (cache.known[keyID] == nil || !fresh) && now.Sub(cache.attemptedAt) >= keyRetryInterval {
		cache.refresh(ctx, now)
	}
	if found := cache.known[keyID]; found != nil && now.Sub(cache.fetchedAt) < keyStaleLimit {
		return found, nil
	}
	if cache.failure != nil {
		return nil, fmt.Errorf("fetch clerk signing keys: %w", cache.failure)
	}
	return nil, errUnknownSigningKey
}

func (cache *keyCache) refresh(ctx context.Context, now time.Time) {
	cache.attemptedAt = now
	bounded, cancel := context.WithTimeout(context.WithoutCancel(ctx), keyFetchTimeout)
	defer cancel()
	set, err := cache.fetch(bounded)
	cache.failure = err
	if err != nil {
		return
	}
	cache.known = make(map[string]*clerk.JSONWebKey, len(set.Keys))
	for _, key := range set.Keys {
		if key != nil {
			cache.known[key.KeyID] = key
		}
	}
	cache.fetchedAt = now
}

func ConfigFromEnv() (ClerkConfig, error) {
	return configFromLookup(os.Getenv)
}

func configFromLookup(lookup func(string) string) (ClerkConfig, error) {
	secretKey := strings.TrimSpace(lookup("CLERK_SECRET_KEY"))
	if secretKey == "" {
		return ClerkConfig{}, errors.New("CLERK_SECRET_KEY is required")
	}
	return ClerkConfig{SecretKey: secretKey}, nil
}

func NewClerkTokenVerifier(cfg ClerkConfig) (*ClerkTokenVerifier, error) {
	if cfg.SecretKey == "" {
		return nil, errors.New("clerk secret key is required")
	}

	client := jwks.NewClient(&clerk.ClientConfig{
		BackendConfig: clerk.BackendConfig{Key: &cfg.SecretKey},
	})

	fetch := func(ctx context.Context) (*clerk.JSONWebKeySet, error) {
		return client.Get(ctx, &jwks.GetParams{})
	}
	return &ClerkTokenVerifier{keys: newKeyCache(fetch)}, nil
}

func (verifier *ClerkTokenVerifier) VerifyIDToken(ctx context.Context, rawIDToken string) (ClerkIdentity, error) {
	unverified, err := jwt.Decode(ctx, &jwt.DecodeParams{Token: rawIDToken})
	if err != nil {
		return ClerkIdentity{}, fmt.Errorf("read clerk session token: %w", err)
	}
	key, err := verifier.keys.key(ctx, unverified.KeyID)
	if err != nil {
		return ClerkIdentity{}, err
	}
	return verifyWith(ctx, &jwt.VerifyParams{Token: rawIDToken, JWK: key, Leeway: clockLeeway})
}

func verifyWith(ctx context.Context, params *jwt.VerifyParams) (ClerkIdentity, error) {
	params.CustomClaimsConstructor = func(context.Context) any { return &sessionTokenClaims{} }
	claims, err := jwt.Verify(ctx, params)
	if err != nil {
		return ClerkIdentity{}, fmt.Errorf("verify clerk session token: %w", err)
	}
	identity := ClerkIdentity{UserID: claims.Subject}
	if custom, ok := claims.Custom.(*sessionTokenClaims); ok && custom.UserID != claims.Subject {
		identity.OriginalUserID = custom.UserID
	}
	return identity, nil
}
