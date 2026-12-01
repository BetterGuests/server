package identity

import (
	"context"
	"errors"
	"testing"

	"github.com/google/uuid"
)

func TestTheSixStatesCanNeverBeListed(t *testing.T) {
	for _, state := range NeverFaceStates {
		if _, err := ParseFaceStates("AZ," + state); !errors.Is(err, ErrFaceStateNeverAllowed) {
			t.Errorf("%s was accepted: %v", state, err)
		}
	}
	if _, err := ParseFaceStates("il"); !errors.Is(err, ErrFaceStateNeverAllowed) {
		t.Errorf("lower-case il was accepted: %v", err)
	}
	if states, err := ParseFaceStates("AZ"); err != nil || len(states) != 1 {
		t.Errorf("AZ: %v %v", states, err)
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
