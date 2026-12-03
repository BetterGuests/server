package identity

import (
	"context"
	"errors"
	"slices"
	"testing"

	"github.com/google/uuid"
)

func TestMarylandAndOregonAreNeverOffered(t *testing.T) {
	for _, raw := range []string{"", "none", "co,il", "AZ"} {
		offered, err := OfferedFaceStates(raw)
		if err != nil {
			t.Fatalf("%q: %v", raw, err)
		}
		for _, state := range NeverFaceStates {
			if slices.Contains(offered, state) {
				t.Errorf("%q offers %s", raw, state)
			}
		}
	}
}

func TestTheDefaultBlockedStatesStayBlockedUntilCounselClearsThem(t *testing.T) {
	offered, err := OfferedFaceStates("")
	if err != nil {
		t.Fatal(err)
	}
	for _, state := range DefaultBlockedFaceStates {
		if slices.Contains(offered, state) {
			t.Errorf("%s is offered by default", state)
		}
	}
	for _, state := range []string{"AZ", "CA", "NY", "FL"} {
		if !slices.Contains(offered, state) {
			t.Errorf("%s is not offered by default", state)
		}
	}
}

func TestACleanedStateIsOfferedAndTheRestStayBlocked(t *testing.T) {
	offered, err := OfferedFaceStates(" co, il ")
	if err != nil {
		t.Fatal(err)
	}
	for _, state := range []string{"CO", "IL", "MD", "OR"} {
		if slices.Contains(offered, state) {
			t.Errorf("%s is offered", state)
		}
	}
	for _, state := range []string{"TX", "WA", "AZ"} {
		if !slices.Contains(offered, state) {
			t.Errorf("%s is not offered", state)
		}
	}
	everyone, err := OfferedFaceStates("none")
	if err != nil || slices.Contains(everyone, "MD") || !slices.Contains(everyone, "IL") {
		t.Errorf("none: %v %v", everyone, err)
	}
}

func TestTheBlockedListMustNameRealStates(t *testing.T) {
	for _, raw := range []string{" , ", "CA,XX", "California"} {
		if _, err := OfferedFaceStates(raw); !errors.Is(err, ErrFaceStates) {
			t.Errorf("%q: %v", raw, err)
		}
	}
}

func TestTheSelfieNeedsWhereYouAreNowToo(t *testing.T) {
	service := NewService(nil, nil, nil).WithFaceComparer(scriptedFaces{}, []string{"AZ"})
	ctx, account := context.Background(), uuid.New()
	if _, err := service.StartAt(ctx, account, true, BiometricPolicyVersion, "AZ", ""); !errors.Is(err, ErrFaceLocationRequired) {
		t.Errorf("no current state: %v", err)
	}
	// An Arizona resident who is in Illinois right now: BIPA covers data
	// captured in Illinois, so no selfie.
	if _, err := service.StartAt(ctx, account, true, BiometricPolicyVersion, "AZ", "IL"); !errors.Is(err, ErrPolicyOutdated) {
		t.Errorf("in Illinois now: %v", err)
	}
	if _, err := service.StartAt(ctx, account, true, BiometricPolicyVersion, "IL", "AZ"); !errors.Is(err, ErrPolicyOutdated) {
		t.Errorf("lives in Illinois: %v", err)
	}
	// Both listed, but nothing can confirm the age: refused.
	if _, err := service.StartAt(ctx, account, true, BiometricPolicyVersion, "AZ", "AZ"); !errors.Is(err, ErrFaceAdultsOnly) {
		t.Errorf("unconfirmed age: %v", err)
	}
	if _, err := service.StartAt(ctx, account, false, BiometricPolicyVersion, "AZ", "AZ"); !errors.Is(err, ErrConsentRequired) {
		t.Errorf("no consent: %v", err)
	}
}

func TestAnUnmeasuredSelfieIsDeletedAtOnce(t *testing.T) {
	objects := newMemoryObjects()
	service := NewService(nil, objects, nil).WithFaceComparer(scriptedFaces{comparison: FaceComparison{Status: FaceCompared, Score: 0.5}}, []string{"AZ"})
	documents := photosFor(objects, map[Side]string{SideFront: "front", SideSelfie: "selfie"})
	match := service.faceOutcome(context.Background(), DriversLicense, "NV", documents)
	if match.Status != FaceMatchUnavailable {
		t.Fatalf("status %s", match.Status)
	}
	for _, document := range documents {
		_, kept := objects.objects[document.ObjectKey]
		if document.Side == SideSelfie && kept {
			t.Error("the selfie was kept although no face was measured")
		}
		if document.Side == SideFront && !kept {
			t.Error("the ID photo was deleted; it stays for the reviewer")
		}
	}
}
