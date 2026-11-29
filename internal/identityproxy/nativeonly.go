package identityproxy

import (
	"errors"
	"net/http"
	"strings"
)

// The native ID check replaces Persona and Stripe Identity. With
// NATIVE_ID_CHECK_ONLY=true the main API stops starting new vendor checks;
// their webhooks keep working so checks already in progress can finish, and
// existing vendor verifications keep counting until they go stale.

var ErrNativeOnlyNeedsService = errors.New("NATIVE_ID_CHECK_ONLY needs IDENTITY_SERVICE_URL and IDENTITY_SERVICE_SECRET")

// NativeOnlyFromLookup reads NATIVE_ID_CHECK_ONLY. It refuses to turn vendor
// checks off when the native service isn't configured, so nobody is left with
// no way to verify.
func NativeOnlyFromLookup(lookup func(string) string, nativeEnabled bool) (bool, error) {
	switch strings.ToLower(strings.TrimSpace(lookup("NATIVE_ID_CHECK_ONLY"))) {
	case "", "false", "0", "no", "off":
		return false, nil
	case "true", "1", "yes", "on":
		if !nativeEnabled {
			return false, ErrNativeOnlyNeedsService
		}
		return true, nil
	default:
		return false, errors.New("NATIVE_ID_CHECK_ONLY must be true or false")
	}
}

// VendorCheckRetired answers the old vendor start route once only the native
// check is offered. The website sends people to /verify/id instead.
func VendorCheckRetired(w http.ResponseWriter, _ *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusGone)
	_, _ = w.Write([]byte(`{"error":"ID checks now run on BetterGuest's own service. Start at /verify/id.","code":"use_native_id_check"}` + "\n"))
}
