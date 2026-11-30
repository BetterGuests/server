package identity

import (
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"errors"
	"time"

	"github.com/google/uuid"
)

// Handoff tokens move a desktop session to the same person's phone.
//   - 32 random bytes (256 bits), shown once in the QR code's URL fragment;
//   - stored only as a SHA-256 hash, so a database leak can't be replayed;
//   - valid for HandoffLifetime, usable once, and bound to one session and
//     one account (the phone must be signed in as that account).
const (
	HandoffLifetime   = 10 * time.Minute
	handoffTokenBytes = 32
)

var (
	ErrHandoffInvalid = errors.New("this link has expired or was already used")
	ErrHandoffAccount = errors.New("sign in with the same account you started on")
)

// NewHandoffToken returns the token to show once and the hash to store.
func NewHandoffToken() (token string, hash []byte, err error) {
	raw := make([]byte, handoffTokenBytes)
	if _, err := rand.Read(raw); err != nil {
		return "", nil, err
	}
	token = base64.RawURLEncoding.EncodeToString(raw)
	return token, HashHandoffToken(token), nil
}

// HashHandoffToken is the lookup key for a presented token.
func HashHandoffToken(token string) []byte {
	sum := sha256.Sum256([]byte(token))
	return sum[:]
}

// Handoff is the stored side of a token.
type Handoff struct {
	SessionID uuid.UUID
	AccountID uuid.UUID
	Hash      []byte
	ExpiresAt time.Time
	UsedAt    *time.Time
}

// Redeemable checks a presented token against its stored record. The caller
// must mark it used in the same transaction that reads it (SELECT … FOR
// UPDATE), so two phones can't both redeem it.
func (handoff Handoff) Redeemable(presented string, accountID uuid.UUID, now time.Time) error {
	if subtle.ConstantTimeCompare(HashHandoffToken(presented), handoff.Hash) != 1 {
		return ErrHandoffInvalid
	}
	if handoff.UsedAt != nil || !now.Before(handoff.ExpiresAt) {
		return ErrHandoffInvalid
	}
	if accountID != handoff.AccountID {
		return ErrHandoffAccount
	}
	return nil
}
