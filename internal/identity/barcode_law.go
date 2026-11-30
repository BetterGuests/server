package identity

import (
	"errors"
	"slices"
	"strings"
)

// Some states restrict electronically reading their driver's licenses
// (docs/identity/BARCODE_STATES.md):
//
//   - NH: RSA 260:14-a restricts scanning a license except for listed
//     purposes; scanning itself can be the offense.
//   - RI: barcode reading is allowed only to check age.
//
// For a license or state ID from these states the barcode is never read: a
// team member reviews the photos only. The person says which state issued
// the ID before sending, so the barcode isn't touched; if a barcode turns
// out to be from one of these states anyway, what was read is dropped
// unused. Nothing from a barcode is ever stored either way.
var barcodeScanRestricted = []string{"NH", "RI"}

var ErrIssuerRequired = errors.New("choose the state that issued your license or ID")

// barcodeScanAllowed reports whether a license from issuer may be scanned.
func barcodeScanAllowed(issuer string) bool {
	return !slices.Contains(barcodeScanRestricted, strings.ToUpper(strings.TrimSpace(issuer)))
}

// validIssuer accepts a two-letter US state or territory code (or a
// Canadian province, which have no such rules here).
func validIssuer(issuer string) bool {
	if len(issuer) != 2 {
		return false
	}
	for _, letter := range issuer {
		if letter < 'A' || letter > 'Z' {
			return false
		}
	}
	return true
}
