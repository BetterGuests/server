package trust

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"strings"
)

// Hasher turns a phone number or a Stripe card fingerprint into a keyed
// hash (HMAC-SHA-256). The same value always gives the same hash, so the
// same phone or card on two accounts is noticed, but without the key the
// hash can't be reversed by trying every phone number. Only hashes are
// stored; the key lives in the API's environment (TRUST_HASH_KEY), never in
// the database.
type Hasher struct{ key []byte }

var (
	ErrWeakHashKey  = errors.New("TRUST_HASH_KEY must be at least 32 random bytes, hex-encoded (64+ hex characters)")
	ErrInvalidPhone = errors.New("not an E.164 phone number")
)

const minKeyBytes = 32

// NewHasher reads a hex-encoded key of at least 32 bytes.
func NewHasher(hexKey string) (Hasher, error) {
	key, err := hex.DecodeString(strings.TrimSpace(hexKey))
	if err != nil || len(key) < minKeyBytes {
		return Hasher{}, ErrWeakHashKey
	}
	return Hasher{key: key}, nil
}

func (hasher Hasher) sum(kind, value string) []byte {
	mac := hmac.New(sha256.New, hasher.key)
	mac.Write([]byte(kind))
	mac.Write([]byte{0})
	mac.Write([]byte(value))
	return mac.Sum(nil)
}

// Phone hashes an E.164 number ("+15555550100"), as Clerk reports it.
func (hasher Hasher) Phone(number string) ([]byte, error) {
	number = strings.TrimSpace(number)
	if len(number) < 8 || len(number) > 16 || number[0] != '+' {
		return nil, ErrInvalidPhone
	}
	for _, digit := range number[1:] {
		if digit < '0' || digit > '9' {
			return nil, ErrInvalidPhone
		}
	}
	return hasher.sum("phone", number), nil
}

// Card hashes a Stripe card fingerprint (the same card number gives the same
// fingerprint within one Stripe account).
func (hasher Hasher) Card(fingerprint string) ([]byte, error) {
	fingerprint = strings.TrimSpace(fingerprint)
	if fingerprint == "" || len(fingerprint) > 64 {
		return nil, errors.New("not a card fingerprint")
	}
	return hasher.sum("card", fingerprint), nil
}
