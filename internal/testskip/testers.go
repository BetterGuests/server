package testskip

import (
	"errors"
	"fmt"
	"net/http"
	"strings"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

// TestersVariable names the accounts that may use the test shortcuts while
// TEST_TIME_SKIP is on. It holds Clerk user IDs (user_...) or account UUIDs,
// separated by commas or spaces, or the single word "all" to let every
// signed-in account use them. Unset or empty means nobody can, so turning
// TEST_TIME_SKIP on by mistake doesn't open ID-check skipping to the public.
const TestersVariable = "TEST_SKIP_ACCOUNTS"

const everyoneSetting = "all"

var ErrInvalidTesters = errors.New(TestersVariable + " must be \"all\" or a list of Clerk user IDs or account IDs")

// Testers is the set of accounts allowed to use the test shortcuts.
type Testers struct {
	everyone bool
	accounts map[uuid.UUID]struct{}
}

// TestersFromLookup reads TestersVariable. An unreadable entry is an error, so
// a typo stops the server from starting instead of silently locking testers
// out or letting everyone in.
func TestersFromLookup(lookup func(string) string) (Testers, error) {
	fields := strings.FieldsFunc(lookup(TestersVariable), func(r rune) bool {
		return r == ',' || r == ' ' || r == '\t' || r == '\n' || r == '\r'
	})
	testers := Testers{accounts: map[uuid.UUID]struct{}{}}
	for _, field := range fields {
		if strings.EqualFold(field, everyoneSetting) {
			if len(fields) != 1 {
				return Testers{}, fmt.Errorf("%w: use \"all\" on its own", ErrInvalidTesters)
			}
			testers.everyone = true
			continue
		}
		id, err := accountFor(field)
		if err != nil {
			return Testers{}, err
		}
		testers.accounts[id] = struct{}{}
	}
	return testers, nil
}

func accountFor(field string) (uuid.UUID, error) {
	if strings.HasPrefix(field, "user_") {
		return accounts.DeterministicID(field), nil
	}
	id, err := uuid.Parse(field)
	if err != nil || id == uuid.Nil {
		return uuid.Nil, fmt.Errorf("%w: %q", ErrInvalidTesters, field)
	}
	return id, nil
}

// Allows reports whether an account may use the test shortcuts.
func (testers Testers) Allows(accountID uuid.UUID) bool {
	if testers.everyone {
		return true
	}
	_, listed := testers.accounts[accountID]
	return listed
}

// Describe says who may use the shortcuts, for the startup log.
func (testers Testers) Describe() string {
	switch {
	case testers.everyone:
		return "every signed-in account"
	case len(testers.accounts) == 0:
		return "nobody (set " + TestersVariable + ")"
	default:
		return fmt.Sprintf("%d listed account(s)", len(testers.accounts))
	}
}

// OnlyTesters answers 404, as if the shortcut didn't exist, for anyone the
// testers list doesn't allow. The website hides its test buttons on a 404.
func OnlyTesters(testers Testers, next http.HandlerFunc) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		accountID, ok := accounts.UserID(r.Context())
		if !ok {
			writeError(w, http.StatusUnauthorized, "authentication required")
			return
		}
		if !testers.Allows(accountID) {
			writeError(w, http.StatusNotFound, "not found")
			return
		}
		next(w, r)
	})
}
