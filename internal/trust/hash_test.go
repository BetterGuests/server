package trust

import (
	"bytes"
	"reflect"
	"strings"
	"testing"
)

func fieldNames(value any) []string {
	kind := reflect.TypeOf(value)
	names := make([]string, kind.NumField())
	for i := range names {
		names[i] = kind.Field(i).Name
	}
	return names
}

const testKey = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"

func TestHashKeyMustBeLongAndHex(t *testing.T) {
	for _, bad := range []string{"", "short", strings.Repeat("ab", 31), strings.Repeat("zz", 40)} {
		if _, err := NewHasher(bad); err == nil {
			t.Errorf("accepted %q", bad)
		}
	}
	if _, err := NewHasher(testKey); err != nil {
		t.Fatal(err)
	}
}

func TestHashesAreKeyedStableAndKindSeparated(t *testing.T) {
	hasher, _ := NewHasher(testKey)
	other, _ := NewHasher(strings.Repeat("ff", 32))
	first, err := hasher.Phone("+15555550100")
	if err != nil {
		t.Fatal(err)
	}
	again, _ := hasher.Phone(" +15555550100 ")
	if !bytes.Equal(first, again) || len(first) != 32 {
		t.Fatal("the same number must give the same 32-byte hash")
	}
	if withOtherKey, _ := other.Phone("+15555550100"); bytes.Equal(first, withOtherKey) {
		t.Fatal("the hash must depend on the key")
	}
	if card, _ := hasher.Card("+15555550100"); bytes.Equal(first, card) {
		t.Fatal("a phone and a card with the same text must not collide")
	}
	if bytes.Contains(first, []byte("5555550100")) {
		t.Fatal("the number must not appear in the hash")
	}
}

func TestOnlyE164NumbersAreHashed(t *testing.T) {
	hasher, _ := NewHasher(testKey)
	for _, bad := range []string{"", "5555550100", "+1 555 555 0100", "+1555555010O", "+12345678901234567"} {
		if _, err := hasher.Phone(bad); err == nil {
			t.Errorf("accepted %q", bad)
		}
	}
}
