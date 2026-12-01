package identity

import (
	"context"
	"errors"
	"slices"
	"strings"

	"github.com/google/uuid"
)

// The selfie comparison is optional and is never offered or run for
// people in these states, or for an ID issued by one of them
// (docs/identity/FACE_MATCH_REGIONS.md):
//
//   - CO: Colorado Privacy Act biometric amendments (HB24-1130).
//   - IL: Biometric Information Privacy Act, 740 ILCS 14: private lawsuits,
//     $1,000-$5,000 per person.
//   - MD: Maryland Online Data Privacy Act: biometric data only when
//     "strictly necessary", consent or not; an optional selfie isn't.
//   - OR: Portland bans private entities' face recognition in places of
//     public accommodation (City Code 34.10). We can't tell Portland from
//     the rest of Oregon, so the whole state is left out.
//   - TX: Capture or Use of Biometric Identifier Act, Bus. & Com. Code 503.001.
//   - WA: RCW 19.375 and the My Health My Data Act (RCW 19.373), which can
//     treat face images themselves as biometric data and allows private suits.
//
// People outside the US are not offered it either: other countries' rules
// (GDPR Article 9, Quebec's Act 25 and others) weren't reviewed.
var FaceExcludedRegions = []string{"CO", "IL", "MD", "OR", "TX", "WA"}

// usRegions: the 50 states, DC and the territories.
var usRegions = strings.Fields(`AK AL AR AZ CA CO CT DC DE FL GA HI IA ID IL IN KS KY LA MA MD ME MI MN MO
	MS MT NC ND NE NH NJ NM NV NY OH OK OR PA RI SC SD TN TX UT VA VT WA WI WV WY AS GU MP PR VI`)

// FaceAllowedRegion reports whether someone who lives in, or is in, region
// may be offered the selfie comparison.
func FaceAllowedRegion(region string) bool {
	return slices.Contains(usRegions, region) && !slices.Contains(FaceExcludedRegions, region)
}

// FaceSkippedRegion: the person opted in, but the ID's issuing state is
// excluded or couldn't be read, so no face was measured. The selfie is
// deleted at once.
const FaceSkippedRegion FaceMatchStatus = "not_offered_region"

var (
	ErrFaceAdultsOnly     = errors.New("the selfie check is only for adults who have confirmed their age; continue without it")
	ErrFaceNotOffered     = errors.New("the selfie check isn't offered where you live or are now; continue without it")
	ErrFaceRegionRequired = errors.New("choose the state you live in and the state you're in now")
)

// FaceRegions are the person's two answers when opting in. They're checked
// and never stored.
type FaceRegions struct {
	Residence string
	Current   string
}

func (regions FaceRegions) check() error {
	residence := strings.ToUpper(strings.TrimSpace(regions.Residence))
	current := strings.ToUpper(strings.TrimSpace(regions.Current))
	if residence == "" || current == "" {
		return ErrFaceRegionRequired
	}
	if !FaceAllowedRegion(residence) || !FaceAllowedRegion(current) {
		return ErrFaceNotOffered
	}
	return nil
}

// licenseRegionAllowed: a license or state ID must show, in its barcode, a
// US state that isn't excluded before any face is measured. A passport has
// no state; the person's own answers decide.
func licenseRegionAllowed(kind DocumentType, license LicenseFacts) bool {
	if kind == Passport {
		return true
	}
	return license.Read && countryFromBarcode(license.Country) == "USA" && FaceAllowedRegion(strings.ToUpper(license.Jurisdiction))
}

// adultChecker is implemented by stores that can confirm the account holder
// is 18 or older (the site's age confirmation). Face data from minors is
// never collected: COPPA under 13, and state laws give minors' data extra
// protection. A store that can't confirm it refuses the selfie.
type adultChecker interface {
	AdultConfirmed(ctx context.Context, accountID uuid.UUID) (bool, error)
}
