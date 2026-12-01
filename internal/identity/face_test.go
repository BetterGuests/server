package identity

import (
	"context"
	"errors"
	"math"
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
		service := NewService(nil, objects, nil).WithFaceComparer(scriptedFaces{comparison: FaceComparison{Status: FaceCompared, Score: 0.5}, seen: &seen})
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
		service := NewService(nil, objects, nil).WithFaceComparer(tc.faces)
		match := service.compareFaces(context.Background(), Passport, photosFor(objects, tc.photos))
		if match.Status != FaceMatchUnavailable || match.Score != nil {
			t.Errorf("%s: %+v", name, match)
		}
	}
}

func TestAScoreIsRoundedAndNoFaceCarriesNone(t *testing.T) {
	both := map[Side]string{SidePassport: "page", SideSelfie: "selfie"}
	objects := newMemoryObjects()
	service := NewService(nil, objects, nil).WithFaceComparer(scriptedFaces{comparison: FaceComparison{Status: FaceCompared, Score: 0.5144999, SeveralFacesInSelfie: true}})
	match := service.compareFaces(context.Background(), Passport, photosFor(objects, both))
	if match.Score == nil || *match.Score != 0.514 || !match.SeveralFacesInSelfie {
		t.Errorf("%+v", match)
	}
	service.WithFaceComparer(scriptedFaces{comparison: FaceComparison{Status: FaceNotFoundInSelfie, Score: 0.7}})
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

func TestTheSelfieIsAnOptionNeverARequirement(t *testing.T) {
	off := NewService(nil, nil, nil)
	if got := off.Requirements(); got.PolicyVersion != PolicyVersion || got.SelfieRequired || got.FaceAvailable {
		t.Errorf("off: %+v", got)
	}
	on := NewService(nil, nil, nil).WithFaceComparer(scriptedFaces{})
	got := on.Requirements()
	if got.PolicyVersion != PolicyVersion || got.SelfieRequired || !got.FaceAvailable ||
		got.FacePolicyVersion != BiometricPolicyVersion || len(got.FaceExcludedRegions) != 6 {
		t.Errorf("on: the document-only check must stay the default, with the selfie offered: %+v", got)
	}
	ctx := context.Background()
	if _, err := off.StartWithFace(ctx, uuid.New(), true, BiometricPolicyVersion, FaceRegions{"MO", "MO"}); !errors.Is(err, ErrPolicyOutdated) {
		t.Errorf("off must not record a biometric consent: %v", err)
	}
	if _, err := on.Start(ctx, uuid.New(), true, BiometricPolicyVersion); !errors.Is(err, ErrFaceRegionRequired) {
		t.Errorf("a biometric consent needs the state answers: %v", err)
	}
	if _, err := on.StartWithFace(ctx, uuid.New(), false, BiometricPolicyVersion, FaceRegions{"MO", "MO"}); !errors.Is(err, ErrConsentRequired) {
		t.Errorf("on must require agreement: %v", err)
	}
}

func TestTheFiveStatesAndNonUSAreNeverOffered(t *testing.T) {
	on := NewService(nil, nil, nil).WithFaceComparer(scriptedFaces{})
	ctx := context.Background()
	for _, regions := range []FaceRegions{
		{"IL", "MO"}, {"MO", "IL"}, // living in, or just visiting, Illinois
		{"TX", "TX"}, {"WA", "ID"}, {"CO", "CO"}, {"MD", "VA"}, {"OR", "OR"}, {"MO", "OR"},
		{"XX", "XX"}, {"ON", "ON"}, {"", "MO"}, {"MO", ""}, {"Missouri", "MO"},
	} {
		if _, err := on.StartWithFace(ctx, uuid.New(), true, BiometricPolicyVersion, regions); err == nil {
			t.Errorf("%+v was offered the selfie", regions)
		}
	}
	for _, region := range []string{"CO", "IL", "MD", "OR", "TX", "WA"} {
		if FaceAllowedRegion(region) {
			t.Errorf("%s must be excluded", region)
		}
	}
}

func TestTheIDsOwnStateDecidesBeforeAnyFaceIsMeasured(t *testing.T) {
	for _, tc := range []struct {
		name    string
		kind    DocumentType
		license LicenseFacts
		want    bool
	}{
		{"Missouri license", DriversLicense, LicenseFacts{Read: true, Jurisdiction: "MO", Country: "USA"}, true},
		{"Illinois license", DriversLicense, LicenseFacts{Read: true, Jurisdiction: "IL", Country: "USA"}, false},
		{"Texas state ID", StateID, LicenseFacts{Read: true, Jurisdiction: "TX"}, false},
		{"unreadable barcode", DriversLicense, LicenseFacts{}, false},
		{"Canadian license", DriversLicense, LicenseFacts{Read: true, Jurisdiction: "ON", Country: "CAN"}, false},
		{"passport: the person's answers decide", Passport, LicenseFacts{}, true},
	} {
		if got := licenseRegionAllowed(tc.kind, tc.license); got != tc.want {
			t.Errorf("%s: %v", tc.name, got)
		}
	}
}
