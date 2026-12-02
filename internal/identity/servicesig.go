package identity

import (
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/google/uuid"
)

// Service-to-service authentication between the main API and the
// identity-verification service. Railway private networking keeps the
// service off the internet; this signature also stops any other process on
// that network from calling it, and binds every request to one account.
//
//	X-Identity-Timestamp: unix seconds
//	X-Identity-Account:   the signed-in account the main API authenticated
//	X-Identity-Nonce:     random, single use within the window
//	X-Identity-Signature: hex HMAC-SHA256(secret, method \n path?query \n
//	                      timestamp \n account \n nonce \n sha256(body))
//
// The query is signed because it carries the issuing state and the guest's
// barcode choice (barcode_law.go), which decide whether a barcode is read.
const (
	HeaderTimestamp = "X-Identity-Timestamp"
	HeaderAccount   = "X-Identity-Account"
	HeaderNonce     = "X-Identity-Nonce"
	HeaderSignature = "X-Identity-Signature"
	signatureWindow = 2 * time.Minute
	minSecretBytes  = 32
)

var (
	ErrWeakServiceSecret = errors.New("IDENTITY_SERVICE_SECRET must be at least 32 bytes")
	ErrBadSignature      = errors.New("request signature is missing, stale, replayed or wrong")
)

func signaturePayload(method, path, timestamp, account, nonce string, body []byte) []byte {
	bodyHash := sha256.Sum256(body)
	return []byte(strings.Join([]string{method, path, timestamp, account, nonce, hex.EncodeToString(bodyHash[:])}, "\n"))
}

// Sign sets the authentication headers on an outgoing request.
func Sign(request *http.Request, secret []byte, account uuid.UUID, body []byte, now time.Time) error {
	if len(secret) < minSecretBytes {
		return ErrWeakServiceSecret
	}
	timestamp := strconv.FormatInt(now.Unix(), 10)
	nonce := uuid.NewString()
	mac := hmac.New(sha256.New, secret)
	mac.Write(signaturePayload(request.Method, request.URL.RequestURI(), timestamp, account.String(), nonce, body))
	request.Header.Set(HeaderTimestamp, timestamp)
	request.Header.Set(HeaderAccount, account.String())
	request.Header.Set(HeaderNonce, nonce)
	request.Header.Set(HeaderSignature, hex.EncodeToString(mac.Sum(nil)))
	return nil
}

// NonceStore records each nonce once across every replica of the service.
type NonceStore interface {
	RememberNonce(ctx context.Context, nonce string) (fresh bool, err error)
}

// Verifier checks incoming signatures and remembers nonces for the window,
// so a captured request can't be replayed. With a NonceStore the memory is
// shared by every replica; without one it's per process.
type Verifier struct {
	secret []byte
	now    func() time.Time
	mu     sync.Mutex
	seen   map[string]time.Time
	nonces NonceStore
}

// WithNonceStore makes replay protection hold across replicas. A store
// error refuses the request (fail closed).
func (verifier *Verifier) WithNonceStore(store NonceStore) *Verifier {
	verifier.nonces = store
	return verifier
}

func NewVerifier(secret []byte) (*Verifier, error) {
	if len(secret) < minSecretBytes {
		return nil, ErrWeakServiceSecret
	}
	return &Verifier{secret: secret, now: time.Now, seen: map[string]time.Time{}}, nil
}

// Verify returns the account the request was signed for.
func (verifier *Verifier) Verify(request *http.Request, body []byte) (uuid.UUID, error) {
	timestamp := request.Header.Get(HeaderTimestamp)
	accountHeader := request.Header.Get(HeaderAccount)
	nonce := request.Header.Get(HeaderNonce)
	signature, err := hex.DecodeString(request.Header.Get(HeaderSignature))
	if err != nil || timestamp == "" || nonce == "" || len(nonce) > 64 {
		return uuid.Nil, ErrBadSignature
	}
	account, err := uuid.Parse(accountHeader)
	if err != nil {
		return uuid.Nil, ErrBadSignature
	}
	seconds, err := strconv.ParseInt(timestamp, 10, 64)
	if err != nil {
		return uuid.Nil, ErrBadSignature
	}
	now := verifier.now()
	signedAt := time.Unix(seconds, 0)
	if now.Sub(signedAt) > signatureWindow || signedAt.Sub(now) > signatureWindow {
		return uuid.Nil, ErrBadSignature
	}
	mac := hmac.New(sha256.New, verifier.secret)
	mac.Write(signaturePayload(request.Method, request.URL.RequestURI(), timestamp, accountHeader, nonce, body))
	if !hmac.Equal(signature, mac.Sum(nil)) {
		return uuid.Nil, ErrBadSignature
	}
	if !verifier.remember(nonce, now) {
		return uuid.Nil, ErrBadSignature
	}
	if verifier.nonces != nil {
		fresh, err := verifier.nonces.RememberNonce(request.Context(), nonce)
		if err != nil || !fresh {
			return uuid.Nil, ErrBadSignature
		}
	}
	return account, nil
}

func (verifier *Verifier) remember(nonce string, now time.Time) bool {
	verifier.mu.Lock()
	defer verifier.mu.Unlock()
	for seen, at := range verifier.seen {
		if now.Sub(at) > 2*signatureWindow {
			delete(verifier.seen, seen)
		}
	}
	if _, used := verifier.seen[nonce]; used {
		return false
	}
	verifier.seen[nonce] = now
	return true
}
