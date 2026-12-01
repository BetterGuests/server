package identity

import (
	"context"
	"errors"
	"math"
	"slices"
	"testing"

	"github.com/google/uuid"
)

type scriptedFaces struct {
	comparison FaceComparison
	err        error
	crash      bool
	seen       *[2][]byte
}

func (faces scriptedFaces) Compare(_ context.Context, documentPhoto, selfie []byte) (FaceComparison, error) {
	if faces.crash {
		panic("model failure")
	}
	if faces.seen != nil {
		faces.seen[0] = append([]byte(nil), documentPhoto...)
		faces.seen[1] = append([]byte(nil), selfie...)
	}
	return faces.comparison, faces.err
}

func photosFor(objects *memoryObjects, sides map[Side]string) []Document {
	var documents []Document
	for side, content := range sides {
		key := uuid.NewString()
		_ = objects.Write(context.Background(), key, "image/jpeg", []byte(content))
		documents = append(documents, Document{Side: side, ObjectKey: key})
	}
	return documents
}

func TestTheSelfieIsComparedWithThePrintedPhotoOnly(t *testing.T) {
	for kind, printed := range map[DocumentType]Side{DriversLicense: SideFront, StateID: SideFront, Passport: SidePassport} {
		objects := newMemoryObjects()
		var seen [2][]byte
		service := NewService(nil, objects, nil).WithFaceComparer(scriptedFaces{comparison: FaceComparison{Status: FaceCompared, Score: 0.5}, seen: &seen}, allowed)
		sides := map[Side]string{printed: "printed photo", SideSelfie: "selfie"}
		if kind != Passport {
			sides[SideBack] = "barcode"
		}
		match := service.compareFaces(context.Background(), kind, photosFor(objects, sides))
		if match.Status != FaceCompared || string(seen[0]) != "printed photo" || string(seen[1]) != "selfie" {
			t.Errorf("%s: %+v compared %q with %q", kind, match, seen[0], seen[1])
		}
	}
}

func TestAComparisonThatFailsLeavesNoScore(t *testing.T) {
	both := map[Side]string{SidePassport: "page", SideSelfie: "selfie"}
	for name, tc := range map[string]struct {
		faces  scriptedFaces
		photos map[Side]string
	}{
		"error":            {scriptedFaces{comparison: FaceComparison{Status: FaceCompared, Score: 0.9}, err: errors.New("failed")}, both},
		"crash":            {scriptedFaces{crash: true}, both},
		"unknown status":   {scriptedFaces{comparison: FaceComparison{Status: "approved", Score: 0.9}}, both},
		"impossible score": {scriptedFaces{comparison: FaceComparison{Status: FaceCompared, Score: 3}}, both},
		"not a number":     {scriptedFaces{comparison: FaceComparison{Status: FaceCompared, Score: math.NaN()}}, both},
		"no selfie":        {scriptedFaces{comparison: FaceComparison{Status: FaceCompared, Score: 0.9}}, map[Side]string{SidePassport: "page"}},
	} {
		objects := newMemoryObjects()
		service := NewService(nil, objects, nil).WithFaceComparer(tc.faces, allowed)
		match := service.compareFaces(context.Background(), Passport, photosFor(objects, tc.photos))
		if match.Status != FaceMatchUnavailable || match.Score != nil {
			t.Errorf("%s: %+v", name, match)
		}
	}
}

func TestAScoreIsRoundedAndNoFaceCarriesNone(t *testing.T) {
	both := map[Side]string{SidePassport: "page", SideSelfie: "selfie"}
	objects := newMemoryObjects()
	service := NewService(nil, objects, nil).WithFaceComparer(scriptedFaces{comparison: FaceComparison{Status: FaceCompared, Score: 0.5144999, SeveralFacesInSelfie: true}}, allowed)
	match := service.compareFaces(context.Background(), Passport, photosFor(objects, both))
	if match.Score == nil || *match.Score != 0.514 || !match.SeveralFacesInSelfie {
		t.Errorf("%+v", match)
	}
	service.WithFaceComparer(scriptedFaces{comparison: FaceComparison{Status: FaceNotFoundInSelfie, Score: 0.7}}, allowed)
	match = service.compareFaces(context.Background(), Passport, photosFor(objects, both))
	if match.Status != FaceNotFoundInSelfie || match.Score != nil {
		t.Errorf("%+v", match)
	}
}

func TestOnlyAFullyValidatedDocumentReachesSelfieCompared(t *testing.T) {
	score := 0.01
	compared := FaceMatch{Status: FaceCompared, Score: &score}
	for _, tc := range []struct {
		document Assurance
		match    FaceMatch
		want     Assurance
	}{
		{AssuranceFormatValidated, compared, AssuranceSelfieCompared},
		{AssuranceFormatValidated, FaceMatch{Status: FaceMatchUnavailable}, AssuranceFormatValidated},
		{AssuranceDocumentReadable, compared, AssuranceDocumentReadable},
		{AssuranceDocumentReceived, compared, AssuranceDocumentReceived},
	} {
		if got := withFaceComparison(Outcome{Assurance: tc.document}, tc.match); got.Assurance != tc.want {
			t.Errorf("%s with %s: %s", tc.document, tc.match.Status, got.Assurance)
		}
	}
}

var allowed = []string{"CA"}

func TestTheConsentVersionFollowsTheFaceFlagAndTheState(t *testing.T) {
	off := NewService(nil, nil, nil)
	if got := off.Requirements("CA"); got != (Requirements{PolicyVersion: PolicyVersion}) {
		t.Errorf("off: %+v", got)
	}
	on := NewService(nil, nil, nil).WithFaceComparer(scriptedFaces{}, allowed)
	if got := on.Requirements("CA"); got != (Requirements{PolicyVersion: PolicyVersion, SelfiePolicyVersion: BiometricPolicyVersion, AskState: true}) {
		t.Errorf("allowed state: %+v", got)
	}
	for _, state := range []string{"", "IL", "ca", "ZZ"} {
		if got := on.Requirements(state); got != (Requirements{PolicyVersion: PolicyVersion, AskState: true}) {
			t.Errorf("state %q: %+v", state, got)
		}
		if _, err := on.Start(context.Background(), uuid.New(), true, BiometricPolicyVersion, state); !errors.Is(err, ErrPolicyOutdated) {
			t.Errorf("state %q must not record a biometric consent: %v", state, err)
		}
	}
	if _, err := off.Start(context.Background(), uuid.New(), true, BiometricPolicyVersion, "CA"); !errors.Is(err, ErrPolicyOutdated) {
		t.Errorf("off must not record a biometric consent: %v", err)
	}
	for _, state := range []string{"CA", "IL", ""} {
		if !on.offers(PolicyVersion, state) {
			t.Errorf("state %q must be able to choose the check without a selfie", state)
		}
	}
	if !on.offers(BiometricPolicyVersion, "CA") || on.offers("", "CA") {
		t.Error("an allowed state may choose the selfie, and an empty version is never offered")
	}
	if _, err := on.Start(context.Background(), uuid.New(), false, BiometricPolicyVersion, "CA"); !errors.Is(err, ErrConsentRequired) {
		t.Errorf("on must require agreement: %v", err)
	}
}

func TestOnlyALicenseFromAnAllowedStateIsMeasured(t *testing.T) {
	both := map[Side]string{SideFront: "front", SideSelfie: "selfie"}
	for name, tc := range map[string]struct {
		license LicenseFacts
		want    FaceMatchStatus
	}{
		"allowed state":        {LicenseFacts{Read: true, Jurisdiction: "CA", Country: "USA"}, FaceCompared},
		"country omitted":      {LicenseFacts{Read: true, Jurisdiction: "CA"}, FaceCompared},
		"other state":          {LicenseFacts{Read: true, Jurisdiction: "IL", Country: "USA"}, FaceMatchUnavailable},
		"other country":        {LicenseFacts{Read: true, Jurisdiction: "CA", Country: "CAN"}, FaceMatchUnavailable},
		"barcode not readable": {LicenseFacts{Jurisdiction: "CA"}, FaceMatchUnavailable},
	} {
		objects := newMemoryObjects()
		service := NewService(nil, objects, nil).WithFaceComparer(scriptedFaces{comparison: FaceComparison{Status: FaceCompared, Score: 0.5}}, allowed)
		match := service.faceOutcome(context.Background(), DriversLicense, usState(tc.license), photosFor(objects, both))
		if match.Status != tc.want {
			t.Errorf("%s: %s", name, match.Status)
		}
	}
}

func TestTheStateListMustNameRealStates(t *testing.T) {
	states, err := ParseFaceStates(" ca, ny,")
	if err != nil || !slices.Equal(states, []string{"CA", "NY"}) {
		t.Errorf("%v, %v", states, err)
	}
	for _, raw := range []string{"", " , ", "CA,XX", "California"} {
		if _, err := ParseFaceStates(raw); !errors.Is(err, ErrFaceStates) {
			t.Errorf("%q: %v", raw, err)
		}
	}
}
