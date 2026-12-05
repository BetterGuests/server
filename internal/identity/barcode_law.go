package identity

import (
	"context"
	"errors"
	"slices"
	"strings"
)

// State license laws (docs/identity/BARCODE_STATES.md). Not reviewed by a
// lawyer.
//
// Passport only: these states restrict even recording or keeping a license
// in electronic form, so a photo of one is never collected.
//   - NH: RSA 263:12, X: no one may "scan, record, retain, or store, in any
//     electronic form", information from a license unless authorized.
//   - RI: R.I. Gen. Laws 31-10-26(k)-(l): private entities may read a
//     license only to check age, and may not store anything read.
//
// No barcode: the barcode is never decoded and the back of the card (which
// carries it) is never collected; a team member reviews the front.
//   - TX: Transp. Code 521.126: accessing or using electronically read
//     license data is an offense outside listed exceptions, even unstored.
//   - VA: Va. Code 59.1-443.3: scanning only for listed purposes; waivers void.
//   - OR: ORS 807.750: private right of action, $5,000+ per violation
//     (raised from $1,000 by SB 1005, 2025), up to treble if willful.
//   - NE: Neb. Rev. Stat. 60-4,111.01: compiling or preserving a license's
//     machine-readable data is a felony; a stored back image could count.
//
// Any guest may also choose not to have their barcode read (Florida's
// 322.143 gives a right to manual entry instead of a scan).
var (
	passportOnlyIssuers = []string{"NH", "RI"}
	noBarcodeIssuers    = []string{"NE", "NH", "OR", "RI", "TX", "VA"}
)

var (
	ErrIssuerRequired = errors.New("choose the state that issued your license or ID")
	ErrPassportOnly   = errors.New("your state's law limits recording driver's licenses, so please use your passport for this check")
)

// Issuer is what the person says about a license or state ID before any
// photo is taken: the state that issued it, and whether they'd rather the
// barcode not be read.
type Issuer struct {
	Region      string
	SkipBarcode bool
}

func (issuer Issuer) region() string { return strings.ToUpper(strings.TrimSpace(issuer.Region)) }

func (issuer Issuer) passportOnly() bool {
	return slices.Contains(passportOnlyIssuers, issuer.region())
}

// PassportOnly reports whether a license or state ID from this US state
// ("NH") can't be used, so its residents are asked for a passport.
func PassportOnly(region string) bool { return Issuer{Region: region}.passportOnly() }

func (issuer Issuer) barcodeAllowed() bool {
	return !issuer.SkipBarcode && !slices.Contains(noBarcodeIssuers, issuer.region())
}

func isLicense(kind DocumentType) bool { return kind == DriversLicense || kind == StateID }

// requiredSides: without a barcode read, only the front of a license is
// collected, so the barcode is never stored even as an image.
func requiredSides(kind DocumentType, issuer Issuer) []Side {
	if isLicense(kind) && !issuer.barcodeAllowed() {
		return []Side{SideFront}
	}
	return kind.Sides()
}

// barcodeScanAllowed reports whether a barcode from region may be used.
func barcodeScanAllowed(region string) bool { return Issuer{Region: region}.barcodeAllowed() }

// validIssuer accepts a two-letter US state, territory or Canadian province.
func validIssuer(region string) bool {
	if len(region) != 2 {
		return false
	}
	for _, letter := range region {
		if letter < 'A' || letter > 'Z' {
			return false
		}
	}
	return true
}

type issuerKey struct{}

// withIssuer carries the person's issuer answer into the store's submit
// check, which decides which sides are required.
func withIssuer(ctx context.Context, issuer Issuer) context.Context {
	return context.WithValue(ctx, issuerKey{}, issuer)
}

func issuerFrom(ctx context.Context) Issuer {
	issuer, _ := ctx.Value(issuerKey{}).(Issuer)
	return issuer
}
