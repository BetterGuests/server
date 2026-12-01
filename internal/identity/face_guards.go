package identity

import (
	"context"
	"errors"
	"slices"

	"github.com/google/uuid"
)

// Guards around the optional selfie comparison, on top of the listed states
// (IDENTITY_FACE_MATCH_STATES). The selfie is off in every state today:
// cmd/identity never attaches a comparer while selfieCheckAllowed is false.
// Not reviewed by a lawyer; see docs/identity/FACE_MATCH_REGIONS.md.

// NeverFaceStates can never be listed, whatever the configuration says:
//
//   - CO: Colorado Privacy Act biometric amendment (HB24-1130): written
//     policy, retention schedule, no refusing service to people who decline.
//   - IL: Biometric Information Privacy Act, 740 ILCS 14: private suits,
//     $1,000-$5,000 per person, no good-faith defense.
//   - MD: Maryland Online Data Privacy Act: biometric data only when
//     "strictly necessary"; an optional selfie isn't.
//   - OR: Portland City Code 34.10 bans private face recognition in places
//     of public accommodation, lodging included.
//   - TX: Capture or Use of Biometric Identifier Act, Bus. & Com. Code
//     503.001: up to $25,000 per violation.
//   - WA: RCW 19.375 and the My Health My Data Act (RCW 19.373): face
//     images can be biometric data; private suits.
var NeverFaceStates = []string{"CO", "IL", "MD", "OR", "TX", "WA"}

var (
	ErrFaceStateNeverAllowed = errors.New("IDENTITY_FACE_MATCH_STATES may not list CO, IL, MD, OR, TX or WA")
	ErrFaceLocationRequired  = errors.New("for the selfie check, choose the state you're in right now; or continue with your ID only")
	ErrFaceAdultsOnly        = errors.New("the selfie check is only for adults who have confirmed their age; continue with your ID only")
)

// adultChecker is implemented by stores that can confirm the account
// confirmed a birth date at least 18 years ago. A store that can't refuses
// the selfie: face data from minors is never collected.
type adultChecker interface {
	AdultConfirmed(ctx context.Context, accountID uuid.UUID) (bool, error)
}

// faceOffered: the selfie comparison is offered only when both where the
// person lives and where they are right now are listed states. BIPA and
// Washington's law reach data collected in the state, whatever the
// person's home state, so residence alone is not enough.
func (service *Service) faceOffered(state, current string) bool {
	return service.faces != nil && state != "" && current != "" &&
		slices.Contains(service.faceStates, state) && slices.Contains(service.faceStates, current)
}

// StartAt begins a check. state is where the person lives; current is where
// they are now (both answers are checked, never stored). The document-only
// check needs neither. The selfie needs both listed, and a confirmed adult.
func (service *Service) StartAt(ctx context.Context, accountID uuid.UUID, consented bool, policyVersion, state, current string) (Started, error) {
	if !consented {
		return Started{}, ErrConsentRequired
	}
	if policyVersion == BiometricPolicyVersion && service.faces != nil {
		if current == "" {
			return Started{}, ErrFaceLocationRequired
		}
		if !service.faceOffered(state, current) {
			return Started{}, ErrPolicyOutdated
		}
		ages, ok := service.store.(adultChecker)
		if !ok {
			return Started{}, ErrFaceAdultsOnly
		}
		adult, err := ages.AdultConfirmed(ctx, accountID)
		if err != nil {
			return Started{}, err
		}
		if !adult {
			return Started{}, ErrFaceAdultsOnly
		}
	}
	return service.Start(ctx, accountID, consented, policyVersion, state)
}

// selfieDeleter marks a removed photo deleted (the worker's own function).
type selfieDeleter interface {
	MarkDeleted(ctx context.Context, documentID uuid.UUID) error
}

// deleteUnmeasuredSelfie removes a selfie that won't be compared (the ID's
// state isn't listed, or its barcode couldn't be read), right away instead
// of at the decision. If it fails, the row stays and the worker retries.
func (service *Service) deleteUnmeasuredSelfie(ctx context.Context, documents []Document) {
	if service.objects == nil {
		return
	}
	deleter, _ := service.store.(selfieDeleter)
	for _, document := range documents {
		if document.Side != SideSelfie || document.Deleted {
			continue
		}
		if err := service.objects.Remove(context.WithoutCancel(ctx), document.ObjectKey); err != nil {
			continue
		}
		if deleter != nil {
			_ = deleter.MarkDeleted(context.WithoutCancel(ctx), document.ID)
		}
	}
}
